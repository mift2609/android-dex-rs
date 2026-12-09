//! scrcpy-backed video owned by our own process. The scrcpy server creates one
//! virtual display and streams its H.264 over an adb-reversed socket; we demux
//! it, decode with the system `ffmpeg`, and convert to RGBA for egui. No scrcpy
//! window is ever opened — the mirror lives inside our window. On Samsung the
//! virtual display is the DeX desktop.
//!
//! Protocol, verified against the bundled scrcpy 5.0.1:
//!   adb push scrcpy-server /data/local/tmp/scrcpy-server.jar
//!   adb reverse localabstract:scrcpy_<scid> tcp:<port>
//!   adb shell CLASSPATH=... app_process / com.genymobile.scrcpy.Server 5.0.1 \
//!       scid=<scid> audio=false control=false new_display=WxH/DPI
//!   socket: 64-byte device name, 4-byte codec id, 4-byte flags, 4-byte width,
//!   4-byte height, then packets of [8-byte pts+flags][4-byte len][Annex-B data].

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread;

const SERVER_JAR: &str = "/opt/scrcpy/scrcpy-server";
const REMOTE_JAR: &str = "/data/local/tmp/scrcpy-server.jar";
const SERVER_VERSION: &str = "5.0.1";

/// One decoded frame, RGBA8888, top-left origin.
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// A live scrcpy video stream plus the virtual display that hosts it.
pub struct Stream {
    pub width: u32,
    pub height: u32,
    display: Arc<Mutex<Option<i64>>>,
    frames: Receiver<Frame>,
    server: Child,
    ffmpeg: Child,
    sock: String,
    serial: String,
}

impl Stream {
    /// Create a virtual display (WxH/DPI) and mirror it into this process.
    pub fn start(serial: &str, width: u32, height: u32, dpi: u32) -> Result<Self, String> {
        let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
        let port = listener.local_addr().map_err(|e| e.to_string())?.port();
        let scid = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0x5a17c0de);
        let sock = format!("scrcpy_{scid:08x}");

        adb(serial, &["push", SERVER_JAR, REMOTE_JAR])?;
        adb(
            serial,
            &[
                "reverse",
                &format!("localabstract:{sock}"),
                &format!("tcp:{port}"),
            ],
        )?;

        let cmd = format!(
            "CLASSPATH={REMOTE_JAR} app_process / com.genymobile.scrcpy.Server {SERVER_VERSION} \
             scid={scid:08x} log_level=info audio=false control=false \
             new_display={width}x{height}/{dpi}"
        );
        let mut server = Command::new("adb")
            .args(["-s", serial, "shell", &cmd])
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| e.to_string())?;

        // The server logs `New display: WxH/DPI (id=N)` once the display exists.
        let display = Arc::new(Mutex::new(None));
        if let Some(err) = server.stderr.take() {
            let cell = display.clone();
            thread::spawn(move || {
                for line in BufReader::new(err).lines().map_while(Result::ok) {
                    if let Some(id) = parse_display_id(&line) {
                        *cell.lock().unwrap() = Some(id);
                    }
                    eprintln!("[scrcpy] {line}");
                }
            });
        }

        let (mut video, _) = listener.accept().map_err(|e| e.to_string())?;
        let mut name = [0u8; 64];
        read_exact(&mut video, &mut name, "device name")?;
        let mut codec = [0u8; 4];
        read_exact(&mut video, &mut codec, "codec id")?;
        let mut meta = [0u8; 12];
        read_exact(&mut video, &mut meta, "codec meta")?;
        let width = u32::from_be_bytes(meta[4..8].try_into().unwrap());
        let height = u32::from_be_bytes(meta[8..12].try_into().unwrap());

        // ffmpeg decodes H.264 to planar yuv420p; its swscale cannot go straight
        // to RGB for this encoder's ycgco matrix, so we convert in Rust instead.
        let mut ffmpeg = Command::new("ffmpeg")
            .args([
                "-loglevel", "error",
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
            .map_err(|e| e.to_string())?;
        let mut ff_in = ffmpeg.stdin.take().unwrap();
        let mut ff_out = ffmpeg.stdout.take().unwrap();
        if let Some(err) = ffmpeg.stderr.take() {
            thread::spawn(move || {
                for line in BufReader::new(err).lines().map_while(Result::ok) {
                    eprintln!("[ffmpeg] {line}");
                }
            });
        }

        // Demux: packet header + payload -> ffmpeg stdin.
        thread::spawn(move || {
            let mut header = [0u8; 12];
            loop {
                if video.read_exact(&mut header).is_err() {
                    break;
                }
                let len = u32::from_be_bytes(header[8..12].try_into().unwrap()) as usize;
                let mut payload = vec![0u8; len];
                if video.read_exact(&mut payload).is_err() {
                    break;
                }
                if ff_in.write_all(&payload).is_err() {
                    break;
                }
            }
            drop(ff_in);
        });

        // Decode: yuv420p frames -> RGBA -> newest-only channel.
        let (tx, frames) = channel();
        thread::spawn(move || {
            let n = yuv420_len(width, height);
            let mut buf = vec![0u8; n];
            while ff_out.read_exact(&mut buf).is_ok() {
                let rgba = yuv420_to_rgba(width, height, &buf);
                if tx.send(Frame { width, height, rgba }).is_err() {
                    break;
                }
            }
        });

        Ok(Self {
            width,
            height,
            display,
            frames,
            server,
            ffmpeg,
            sock,
            serial: serial.to_string(),
        })
    }

    /// The virtual display id, once the server has reported it.
    pub fn display(&self) -> Option<i64> {
        *self.display.lock().unwrap()
    }

    pub fn alive(&mut self) -> bool {
        matches!(self.server.try_wait(), Ok(None))
    }

    /// Newest decoded frame, discarding any older ones still queued.
    pub fn latest(&self) -> Option<Frame> {
        let mut last = None;
        loop {
            match self.frames.try_recv() {
                Ok(f) => last = Some(f),
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
            }
        }
        last
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        let _ = self.ffmpeg.kill();
        let _ = self.server.kill();
        let _ = Command::new("adb")
            .args(["-s", &self.serial, "reverse", "--remove", &format!("localabstract:{}", self.sock)])
            .status();
        let _ = Command::new("adb")
            .args(["-s", &self.serial, "shell", "pkill -f com.genymobile.scrcpy.Server"])
            .status();
    }
}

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

fn read_exact(r: &mut impl Read, buf: &mut [u8], what: &str) -> Result<(), String> {
    r.read_exact(buf).map_err(|e| format!("read {what}: {e}"))
}

/// `[server] INFO: New display: 1920x1080/420 (id=77)` -> `77`.
fn parse_display_id(line: &str) -> Option<i64> {
    let rest = &line[line.find("New display")?..];
    let rest = &rest[rest.find("(id=")? + 4..];
    rest.split(')').next()?.trim().parse().ok()
}

fn yuv420_len(width: u32, height: u32) -> usize {
    (width * height + width * height / 2) as usize
}

/// Planar yuv420p (BT.709 limited range) -> RGBA, so the ycgco conversion never
/// reaches swscale.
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
            let base = 1.164 * (y - 16.0);
            let px = (row * w + col) * 4;
            out[px] = clamp8(base + 1.793 * v);
            out[px + 1] = clamp8(base - 0.213 * u - 0.533 * v);
            out[px + 2] = clamp8(base + 2.112 * u);
            out[px + 3] = 255;
        }
    }
    out
}

fn clamp8(v: f32) -> u8 {
    v.clamp(0.0, 255.0) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_id_parsed() {
        assert_eq!(
            parse_display_id("[server] INFO: New display: 1920x1080/420 (id=77)"),
            Some(77)
        );
        assert_eq!(parse_display_id("Device: [samsung] SM-F731B"), None);
    }

    #[test]
    fn yuv_len_and_size() {
        assert_eq!(yuv420_len(4, 2), 12);
        let rgba = yuv420_to_rgba(2, 2, &[0u8; 6]);
        assert_eq!(rgba.len(), 16);
    }
}
