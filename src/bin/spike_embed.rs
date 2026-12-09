//! Spike: talk to scrcpy-server from Rust, demux the H.264 stream, decode with
//! the system `ffmpeg` binary and write a PNG frame (headless proof that a Rust
//! client can own the video, so the mirror can live inside the egui window).
//!
//! Run: cargo run --bin spike_embed -- <serial> <out.png>
//!
//! Protocol verified against scrcpy 5.0.1:
//!   adb push scrcpy-server.jar /data/local/tmp/
//!   adb reverse localabstract:scrcpy_<scid> tcp:<port>
//!   adb shell CLASSPATH=... app_process / com.genymobile.scrcpy.Server 5.0.1 ...
//!   -> 64-byte device name, 4-byte codec id, then 12-byte packets
//!      (8-byte pts+flags, 4-byte length). Config bit: 1<<63, keyframe: 1<<62.

use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::TcpListener;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

const SERVER_JAR: &str = "/opt/scrcpy/scrcpy-server";
const REMOTE_JAR: &str = "/data/local/tmp/scrcpy-server.jar";
const SERVER_VERSION: &str = "5.0.1";
const SCID: u32 = 0x5a17c0de;
const PORT: u16 = 27183;

fn adb(serial: &str, args: &[&str]) -> Result<Vec<u8>, String> {
    let out = Command::new("adb")
        .args(["-s", serial])
        .args(args)
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(out.stdout)
}

fn main() {
    let mut args = std::env::args().skip(1);
    let serial = args.next().unwrap_or_else(|| "RRCRB00Z6MV".into());
    let out_png = args
        .next()
        .unwrap_or_else(|| "/tmp/opencode/spike_frame.png".into());
    let max_size: u32 = args.next().and_then(|s| s.parse().ok()).unwrap_or(1920);

    let scid_hex = format!("{SCID:08x}");
    let sock = format!("scrcpy_{scid_hex}");

    let listener = TcpListener::bind(("127.0.0.1", PORT)).expect("bind");
    println!("listening on 127.0.0.1:{PORT}");

    adb(&serial, &["push", SERVER_JAR, REMOTE_JAR]).expect("push server");
    adb(
        &serial,
        &[
            "reverse",
            &format!("localabstract:{sock}"),
            &format!("tcp:{PORT}"),
        ],
    )
    .expect("adb reverse");

    let new_display = std::env::var("SPIKE_NEWDISPLAY").ok();
    let server_cmd = format!(
        "CLASSPATH={REMOTE_JAR} app_process / com.genymobile.scrcpy.Server {SERVER_VERSION} \
         scid={scid_hex} log_level=info audio=false control=false max_size={max_size}{}",
        new_display
            .map(|d| format!(" new_display={d}"))
            .unwrap_or_default()
    );
    let mut server: Child = Command::new("adb")
        .args(["-s", &serial, "shell", &server_cmd])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn server");
    std::thread::spawn(move || {
        if let Some(err) = server.stderr.take() {
            for line in BufReader::new(err).lines().map_while(Result::ok) {
                eprintln!("[server] {line}");
            }
        }
    });

    let (mut conn, peer) = listener.accept().expect("accept");
    conn.set_read_timeout(Some(Duration::from_secs(10))).ok();
    println!("connected from {peer}");

    let mut name = [0u8; 64];
    read_exact(&mut conn, &mut name, "device name");
    println!(
        "device: {:?}",
        String::from_utf8_lossy(&name).trim_end_matches('\0')
    );

    let mut codec_id = [0u8; 4];
    read_exact(&mut conn, &mut codec_id, "codec id");
    // scrcpy 5.x video metadata is 16 bytes total: codec id (4), then a 12-byte
    // block holding flags (4), width (4) and height (4).
    let mut meta = [0u8; 12];
    read_exact(&mut conn, &mut meta, "codec meta");
    let width = u32::from_be_bytes(meta[4..8].try_into().unwrap());
    let height = u32::from_be_bytes(meta[8..12].try_into().unwrap());
    println!(
        "codec: {:?} {width}x{height}",
        String::from_utf8_lossy(&codec_id)
    );

    // Decode with the system ffmpeg: h264 in, raw RGBA out at native size.
    let mut ff = Command::new("ffmpeg")
        .args([
            "-loglevel", "info",
            "-f", "h264",
            "-i", "pipe:0",
            "-f", "rawvideo",
            "-pix_fmt", "yuv420p",
            "pipe:1",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn ffmpeg");
    let mut ff_in = ff.stdin.take().unwrap();
    let mut ff_out = ff.stdout.take().unwrap();

    // Drain ffmpeg's log so it never blocks on a full pipe.
    let ff_err = ff.stderr.take().unwrap();
    std::thread::spawn(move || {
        for line in BufReader::new(ff_err).lines().map_while(Result::ok) {
            eprintln!("[ffmpeg] {line}");
        }
    });

    // Packets -> ffmpeg stdin. Each payload is already Annex-B (config = SPS+PPS,
    // then one access unit per packet), so they are written through untouched.
    std::thread::spawn(move || {
        let mut header = [0u8; 12];
        let mut packets = 0u64;
        let mut raw_file = std::fs::File::create("/tmp/opencode/spike.h264").ok();
        loop {
            if conn.read_exact(&mut header).is_err() {
                break;
            }
            let flags = u64::from_be_bytes(header[0..8].try_into().unwrap());
            let len = u32::from_be_bytes(header[8..12].try_into().unwrap()) as usize;
            let mut payload = vec![0u8; len];
            if conn.read_exact(&mut payload).is_err() {
                break;
            }
            if let Some(f) = raw_file.as_mut() {
                let _ = f.write_all(&payload);
            }
            if packets < 3 {
                eprintln!(
                    "pkt {packets}: flags={flags:#018x} len={len} head={}",
                    payload
                        .iter()
                        .take(8)
                        .map(|b| format!("{b:02x}"))
                        .collect::<Vec<_>>()
                        .join(" ")
                );
            }
            packets += 1;
            if ff_in.write_all(&payload).is_err() {
                break;
            }
        }
    });

    // Decode continuously; keep the newest frame, then save the last one seen
    // after the display has had time to finish drawing (DeX home + taskbar).
    let n = yuv420_len(width, height);
    let (ftx, frx) = std::sync::mpsc::channel::<Vec<u8>>();
    std::thread::spawn(move || {
        let mut buf = vec![0u8; n];
        while ff_out.read_exact(&mut buf).is_ok() {
            if ftx.send(buf.clone()).is_err() {
                break;
            }
        }
    });

    let deadline = std::time::Instant::now() + Duration::from_secs(6);
    let mut yuv: Option<Vec<u8>> = None;
    loop {
        match frx.recv_timeout(Duration::from_millis(500)) {
            Ok(f) => yuv = Some(f),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                if yuv.is_some() && std::time::Instant::now() >= deadline {
                    break;
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
        if std::time::Instant::now() >= deadline {
            break;
        }
    }
    let yuv = yuv.expect("no frames decoded");

    let rgba = yuv420_to_rgba(width, height, &yuv);
    image::RgbaImage::from_raw(width, height, rgba)
        .expect("rgba")
        .save(&out_png)
        .expect("save png");
    let lit = yuv.iter().filter(|b| **b > 24).count();
    println!(
        "saved {out_png} ({width}x{height}), {lit}/{} non-black luma bytes",
        yuv.len()
    );

    let _ = ff.kill();
    let _ = adb(&serial, &["reverse", "--remove", &format!("localabstract:{sock}")]);
    let _ = adb(&serial, &["shell", "pkill -f com.genymobile.scrcpy.Server"]);
}

/// Index of the first `00 00 00 01` (Annex-B start code).
#[allow(dead_code)]
fn find_start_code(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == [0, 0, 0, 1])
}

fn yuv420_len(width: u32, height: u32) -> usize {
    (width * height + width * height / 2) as usize
}

/// Planar yuv420p (BT.709 limited range) -> RGBA. Kept in Rust so ffmpeg never
/// has to convert (its swscale chokes on the encoder's ycgco matrix).
fn yuv420_to_rgba(width: u32, height: u32, yuv: &[u8]) -> Vec<u8> {
    let (w, h) = (width as usize, height as usize);
    let (y_plane, chroma) = yuv.split_at(w * h);
    let (u_plane, v_plane) = chroma.split_at(w * h / 4);
    let mut out = vec![0u8; w * h * 4];
    for row in 0..h {
        for col in 0..w {
            let y = y_plane[row * w + col] as f32;
            let c = (row / 2) * (w / 2) + col / 2;
            let u = u_plane[c] as f32 - 128.0;
            let v = v_plane[c] as f32 - 128.0;
            let (r, g, b) = (
                1.164 * (y - 16.0) + 1.793 * v,
                1.164 * (y - 16.0) - 0.213 * u - 0.533 * v,
                1.164 * (y - 16.0) + 2.112 * u,
            );
            let px = (row * w + col) * 4;
            out[px] = clamp8(r);
            out[px + 1] = clamp8(g);
            out[px + 2] = clamp8(b);
            out[px + 3] = 255;
        }
    }
    out
}

fn clamp8(v: f32) -> u8 {
    v.clamp(0.0, 255.0) as u8
}

/// "Stream #0:0: Video: h264 ..., 1080x2640, ..." -> (1080, 2640).
#[allow(dead_code)]
fn parse_wh(line: &str) -> Option<(u32, u32)> {
    if !line.contains("Video: h264") {
        return None;
    }
    line.split(|c: char| c == ',' || c == ' ').find_map(|tok| {
        let (w, h) = tok.split_once('x')?;
        Some((w.parse().ok()?, h.parse().ok()?))
    })
}

fn read_exact(r: &mut impl Read, buf: &mut [u8], what: &str) {
    if let Err(e) = r.read_exact(buf) {
        let hint = if e.kind() == ErrorKind::UnexpectedEof {
            "eof".to_string()
        } else {
            e.to_string()
        };
        panic!("read {what}: {hint}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_size() {
        let line = "  Stream #0:0: Video: h264 (High 4:4:4), yuv444p, 1080x2640, 60 fps";
        assert_eq!(parse_wh(line), Some((1080, 2640)));
        assert_eq!(parse_wh("Stream #0:0: Audio: aac"), None);
    }

    #[test]
    fn finds_start_code() {
        assert_eq!(find_start_code(&[0x40, 0, 0, 0, 0, 0, 0x20, 0, 0, 0, 1, 0x67]), Some(7));
        assert_eq!(find_start_code(&[1, 2, 3]), None);
    }
}
