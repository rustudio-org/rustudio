//! `--record FILE.mp4`: a headless run as a video, for test runs that an
//! agent or a person watches afterwards.
//!
//! The offscreen frame (offscreen.rs) is read back on the run's clock and
//! piped as raw RGBA into ffmpeg (`RUSTUDIO_FFMPEG`, else `ffmpeg` on the
//! PATH), which encodes H.264: `h264_videotoolbox` on macOS, `libx264`
//! elsewhere, or `RUSTUDIO_RECORD_CODEC`. A video frame is due every
//! 1/`--record-fps` seconds (30 by default) of that clock, so with
//! `--fixed-dt` the video plays at game speed however fast or slow the
//! machine drew it: each video frame shows the last frame drawn at or
//! before its time, and a step longer than a video frame fills several.
//! A run that plays (--play / --play-only) records from Play's start,
//! like the harness times with --from-play; any other run from its first
//! frame.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::Mutex;
use std::thread::JoinHandle;

pub const DEFAULT_FPS: f64 = 30.0;
/// Frames waiting for ffmpeg before drawing waits for it.
const QUEUE: usize = 4;

struct Config {
    path: PathBuf,
    fps: f64,
}

struct Active {
    tx: Option<SyncSender<(Vec<u8>, u32)>>,
    writer: Option<JoinHandle<Result<(), String>>>,
    child: Child,
    size: [u32; 2],
    /// The run clock's time of video frame 0.
    start: f64,
    /// Video frames written (queued) so far.
    frames: u64,
}

static CONFIG: Mutex<Option<Config>> = Mutex::new(None);
/// Recording may begin: from the start, or once Play started ([`arm`]).
static ARMED: AtomicBool = AtomicBool::new(false);
static ACTIVE: Mutex<Option<Active>> = Mutex::new(None);
/// Set once recording failed or finished: nothing more is recorded.
static DONE: AtomicBool = AtomicBool::new(false);
static SUMMARY: Mutex<Option<serde_json::Value>> = Mutex::new(None);

/// `--record-fps`: a positive rate up to 240.
pub fn parse_fps(v: &str) -> Option<f64> {
    v.parse::<f64>().ok().filter(|f| f.is_finite() && *f > 0.0 && *f <= 240.0)
}

/// Records the run to `path` at `fps` frames per second of the run's clock,
/// from the first frame, or from Play's start with `wait_for_play`.
pub fn configure(path: PathBuf, fps: f64, wait_for_play: bool) {
    *CONFIG.lock().unwrap() = Some(Config { path, fps });
    ARMED.store(!wait_for_play, Ordering::SeqCst);
}

/// Whether this run records (`--record`).
pub fn requested() -> bool {
    CONFIG.lock().unwrap().is_some() && !DONE.load(Ordering::SeqCst)
}

/// Play started: a run waiting for it starts recording with the next frame.
pub fn arm() {
    ARMED.store(true, Ordering::SeqCst);
}

/// How many video frames the frame drawn at run time `t` (seconds) fills:
/// 0 when none is due. Starts ffmpeg at the first due frame.
pub fn due(t: f64, size: [u32; 2]) -> u32 {
    if !ARMED.load(Ordering::SeqCst) || DONE.load(Ordering::SeqCst) {
        return 0;
    }
    let Some((path, fps)) = CONFIG.lock().unwrap().as_ref().map(|c| (c.path.clone(), c.fps)) else {
        return 0;
    };
    let mut active = ACTIVE.lock().unwrap();
    if active.is_none() {
        match start(&path, fps, size, t) {
            Ok(a) => *active = Some(a),
            Err(e) => {
                eprintln!("--record: {e}");
                DONE.store(true, Ordering::SeqCst);
                *SUMMARY.lock().unwrap() = Some(serde_json::json!({"path": path, "error": e}));
                return 0;
            }
        }
    }
    let a = active.as_mut().unwrap();
    if a.size != size {
        return 0;
    }
    // Video frames 0..=n have their time at or before t.
    let n = ((t - a.start) * fps + 1e-6).floor();
    if n < 0.0 {
        return 0;
    }
    let target = n as u64 + 1;
    target.saturating_sub(a.frames).min(u32::MAX as u64) as u32
}

/// The frame's pixels (RGBA, `size` of [`due`]) for `copies` video frames.
pub fn push(rgba: Vec<u8>, copies: u32) {
    if copies == 0 {
        return;
    }
    let mut active = ACTIVE.lock().unwrap();
    let Some(a) = active.as_mut() else { return };
    let Some(tx) = a.tx.as_ref() else { return };
    if tx.send((rgba, copies)).is_err() {
        // (the writer stopped: ffmpeg ended; finish reports why)
        a.tx = None;
        return;
    }
    a.frames += copies as u64;
}

/// Ends the video: waits for ffmpeg to write the file. Returns what
/// --result reports (path, frames, fps, seconds, or the error); None when
/// the run doesn't record. Safe to call more than once.
pub fn finish() -> Option<serde_json::Value> {
    let fps = CONFIG.lock().unwrap().as_ref().map(|c| c.fps)?;
    DONE.store(true, Ordering::SeqCst);
    if let Some(mut a) = ACTIVE.lock().unwrap().take() {
        drop(a.tx.take());
        let written = a.writer.take().map(|w| w.join().unwrap_or_else(|_| Err("writer panicked".into())));
        let status = a.child.wait();
        let path = CONFIG.lock().unwrap().as_ref().map(|c| c.path.clone()).unwrap_or_default();
        let mut stderr = String::new();
        if let Some(mut e) = a.child.stderr.take() {
            let _ = std::io::Read::read_to_string(&mut e, &mut stderr);
        }
        let error = match (written, status) {
            (_, Err(e)) => Some(format!("ffmpeg: {e}")),
            (_, Ok(s)) if !s.success() => Some(format!("ffmpeg failed ({s}): {}", stderr.trim())),
            (Some(Err(e)), _) => Some(e),
            _ => None,
        };
        let summary = match error {
            Some(e) => {
                eprintln!("--record: {e}");
                serde_json::json!({"path": path, "error": e})
            }
            None => {
                println!("[video] {}", path.display());
                serde_json::json!({
                    "path": path,
                    "frames": a.frames,
                    "fps": fps,
                    "seconds": a.frames as f64 / fps,
                    "size": a.size,
                })
            }
        };
        *SUMMARY.lock().unwrap() = Some(summary);
    }
    let summary = SUMMARY.lock().unwrap().clone();
    Some(summary.unwrap_or_else(|| {
        let path = CONFIG.lock().unwrap().as_ref().map(|c| c.path.clone()).unwrap_or_default();
        serde_json::json!({"path": path, "error": "no frame was recorded"})
    }))
}

fn ffmpeg() -> PathBuf {
    std::env::var_os("RUSTUDIO_FFMPEG").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("ffmpeg"))
}

/// The encoder's arguments: hardware H.264 on macOS, x264 elsewhere.
fn codec_args() -> Vec<String> {
    let codec = std::env::var("RUSTUDIO_RECORD_CODEC").ok().filter(|c| !c.is_empty());
    let codec = codec.unwrap_or_else(|| if cfg!(target_os = "macos") { "h264_videotoolbox" } else { "libx264" }.into());
    let mut args = vec!["-c:v".to_string(), codec.clone()];
    match codec.as_str() {
        "libx264" => args.extend(["-preset", "veryfast", "-crf", "23"].map(String::from)),
        "h264_videotoolbox" => args.extend(["-b:v", "6M", "-allow_sw", "1"].map(String::from)),
        _ => {}
    }
    args
}

fn start(path: &Path, fps: f64, size: [u32; 2], t: f64) -> Result<Active, String> {
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).map_err(|e| format!("can't make {}: {e}", dir.display()))?;
    }
    let mut cmd = Command::new(ffmpeg());
    cmd.args(["-hide_banner", "-loglevel", "error", "-y", "-f", "rawvideo", "-pix_fmt", "rgba"])
        .arg("-s")
        .arg(format!("{}x{}", size[0], size[1]))
        .arg("-framerate")
        .arg(format!("{fps}"))
        .args(["-i", "pipe:0", "-an"])
        // (yuv420p needs even sizes)
        .args(["-vf", "pad=ceil(iw/2)*2:ceil(ih/2)*2"])
        .args(codec_args())
        .args(["-pix_fmt", "yuv420p", "-movflags", "+faststart"])
        .arg(path)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| {
        format!(
            "can't start {} ({e}): install ffmpeg (brew install ffmpeg, apt install ffmpeg) or set RUSTUDIO_FFMPEG",
            ffmpeg().display()
        )
    })?;
    let stdin = child.stdin.take().ok_or("ffmpeg has no input")?;
    let (tx, rx) = sync_channel::<(Vec<u8>, u32)>(QUEUE);
    let writer = std::thread::Builder::new()
        .name("record".into())
        .spawn(move || write_frames(stdin, rx))
        .map_err(|e| e.to_string())?;
    Ok(Active { tx: Some(tx), writer: Some(writer), child, size, start: t, frames: 0 })
}

fn write_frames(mut stdin: ChildStdin, rx: std::sync::mpsc::Receiver<(Vec<u8>, u32)>) -> Result<(), String> {
    for (frame, copies) in rx {
        for _ in 0..copies {
            stdin.write_all(&frame).map_err(|e| format!("writing to ffmpeg: {e}"))?;
        }
    }
    stdin.flush().map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fps_must_be_a_positive_rate() {
        assert_eq!(parse_fps("30"), Some(30.0));
        assert_eq!(parse_fps("59.94"), Some(59.94));
        assert_eq!(parse_fps("0"), None);
        assert_eq!(parse_fps("-5"), None);
        assert_eq!(parse_fps("fast"), None);
        assert_eq!(parse_fps("1000"), None);
    }
}
