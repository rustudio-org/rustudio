//! Moving pictures: the frames of a run at an even rate, written as a video,
//! a GIF or numbered PNGs while it goes on (`--record`, MCP `advance`), and
//! the files MCP `record_view` leaves.
//!
//! Times are the run's own (sim_clock.rs). On simulated time every picture is
//! a whole number of steps after the one before it, however long the machine
//! took for them. In real time a picture that came late is preceded by copies
//! of the last one, so the film keeps the game's speed.

use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;

use image::{imageops, Rgba, RgbaImage};

/// Width, height and RGBA8 pixels of a frame.
pub(crate) type Pixels = (u32, u32, Vec<u8>);
/// A frame on its way back from the GPU.
pub(crate) type Readback = Receiver<Result<Pixels, String>>;

/// The longest side of a GIF's pictures (and of `record_view`'s files, whose
/// 48 pictures then stay under 125 MB in memory).
pub(crate) const SMALL: u32 = 800;

/// Where the pictures go.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Save {
    Gif(PathBuf),
    /// 0000.png, 0001.png, ...
    Folder(PathBuf),
    /// .mp4 or .webm, made by the ffmpeg on PATH.
    Video(PathBuf),
}

impl Save {
    pub(crate) fn of(p: PathBuf) -> Result<Save, String> {
        match p.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).as_deref() {
            None => Ok(Save::Folder(p)),
            Some("gif") => Ok(Save::Gif(p)),
            Some("mp4" | "webm") => Ok(Save::Video(p)),
            Some(_) => Err(format!("{}: must end in .mp4, .webm or .gif, or have no extension for a folder of PNGs", p.display())),
        }
    }

    pub(crate) fn path(&self) -> &Path {
        let (Save::Gif(p) | Save::Folder(p) | Save::Video(p)) = self;
        p
    }

    /// Refuses what couldn't be saved, before recording rather than after.
    pub(crate) fn prepare(&self) -> Result<(), String> {
        if let Save::Folder(d) = self {
            if d.exists() {
                if !d.is_dir() {
                    return Err(format!("{} is not a folder", d.display()));
                }
                if std::fs::read_dir(d).map_err(|e| format!("{}: {e}", d.display()))?.next().is_some() {
                    return Err(format!("{} is not empty; use a fresh folder", d.display()));
                }
                return Ok(());
            }
            return std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()));
        }
        if let Some(d) = self.path().parent().filter(|d| !d.as_os_str().is_empty() && !d.is_dir()) {
            return Err(format!("{} is not a folder", d.display()));
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Save::Video(p) = self {
            if let Err(e) = ffmpeg().arg("-version").output() {
                return Err(format!(
                    "{}: a video needs ffmpeg on PATH ({e}). Install it (package \"ffmpeg\"), or name a .gif or a folder (no extension) instead",
                    p.display()
                ));
            }
        }
        Ok(())
    }

    /// The size a `w`x`h` picture is written at.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn size(&self, w: u32, h: u32) -> (u32, u32) {
        if matches!(self, Save::Gif(_)) { fit(w, h, SMALL, SMALL) } else { (w, h) }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn ffmpeg() -> std::process::Command {
    let mut c = std::process::Command::new("ffmpeg");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    }
    c.stdin(std::process::Stdio::null());
    c
}

pub(crate) fn picture_path(dir: &Path, i: usize) -> PathBuf {
    dir.join(format!("{i:04}.png"))
}

/// `w`x`h` scaled down (never up) to fit in `max_w`x`max_h`.
pub(crate) fn fit(w: u32, h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    let k = (max_w as f64 / w as f64).min(max_h as f64 / h as f64).min(1.0);
    (((w as f64 * k).round() as u32).max(1), ((h as f64 * k).round() as u32).max(1))
}

/// `img` at exactly `size`: a view resized while recording is fitted in,
/// centred on black.
pub(crate) fn scaled(img: &RgbaImage, size: (u32, u32)) -> RgbaImage {
    if img.dimensions() == size {
        return img.clone();
    }
    let (mut w, mut h) = fit(img.width(), img.height(), size.0, size.1);
    if w + 1 >= size.0 && h + 1 >= size.1 {
        // The same shape: `size` was rounded to whole pixels.
        (w, h) = size;
    }
    let small = imageops::thumbnail(img, w, h);
    if (w, h) == size {
        return small;
    }
    let mut out = RgbaImage::from_pixel(size.0, size.1, Rgba([0, 0, 0, 255]));
    imageops::replace(&mut out, &small, ((size.0 - w) / 2) as i64, ((size.1 - h) / 2) as i64);
    out
}

/// An opaque picture of a frame's pixels.
pub(crate) fn picture((w, h, mut rgba): Pixels) -> Result<RgbaImage, String> {
    for px in rgba.chunks_exact_mut(4) {
        px[3] = 255;
    }
    RgbaImage::from_raw(w, h, rgba).ok_or_else(|| "The view's pixels didn't make an image".into())
}

/// How many units of `rate` a second a picture shown until `end` still gets
/// after `shown` of them: the rounding doesn't add up.
fn units(end: f64, rate: f64, shown: u64) -> u64 {
    ((end * rate).round() as u64).saturating_sub(shown)
}

/// Writes pictures one after the other, each with how long it is shown.
pub(crate) struct Writer {
    to: To,
    path: PathBuf,
    size: (u32, u32),
    /// Seconds, and hundredths (a GIF's unit) or video frames, so far.
    end: f64,
    shown: u64,
}

enum To {
    Folder { next: usize },
    Gif(Box<image::codecs::gif::GifEncoder<std::io::BufWriter<std::fs::File>>>),
    #[cfg(not(target_arch = "wasm32"))]
    Video { ffmpeg: std::process::Child, fps: f64 },
}

impl Writer {
    /// `fps`: a video's rate (a GIF and a folder have none of their own).
    #[cfg_attr(target_arch = "wasm32", allow(unused_variables))]
    pub(crate) fn open(save: &Save, size: (u32, u32), fps: f64) -> Result<Writer, String> {
        let path = save.path().to_path_buf();
        let failed = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
        let to = match save {
            Save::Folder(_) => To::Folder { next: 0 },
            Save::Gif(p) => {
                use image::codecs::gif::{GifEncoder, Repeat};
                let file = std::fs::File::create(p).map_err(|e| failed(&e))?;
                // (speed 10 of 1..30: the encoder's own recommended middle)
                let mut gif = GifEncoder::new_with_speed(std::io::BufWriter::new(file), 10);
                gif.set_repeat(Repeat::Infinite).map_err(|e| failed(&e))?;
                To::Gif(Box::new(gif))
            }
            #[cfg(target_arch = "wasm32")]
            Save::Video(_) => return Err(failed(&"not available on the web")),
            #[cfg(not(target_arch = "wasm32"))]
            Save::Video(p) => {
                use std::process::Stdio;
                let mut c = ffmpeg();
                c.args(["-loglevel", "error", "-y", "-f", "rawvideo", "-pix_fmt", "rgba"])
                    .args(["-s", &format!("{}x{}", size.0, size.1), "-r", &fps.to_string(), "-i", "-"])
                    // (4:2:0, what players take, has even sides)
                    .args(["-vf", "pad=ceil(iw/2)*2:ceil(ih/2)*2", "-pix_fmt", "yuv420p"]);
                if p.extension().is_some_and(|e| e.eq_ignore_ascii_case("mp4")) {
                    c.args(["-movflags", "+faststart"]);
                } else {
                    // (VP9 as it comes takes 10 s for 5 s of 720p)
                    c.args(["-deadline", "realtime", "-cpu-used", "5", "-row-mt", "1"]);
                }
                let ffmpeg = c.arg(p).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn();
                To::Video { ffmpeg: ffmpeg.map_err(|e| format!("ffmpeg: {e}"))?, fps }
            }
        };
        Ok(Writer { to, path, size, end: 0.0, shown: 0 })
    }

    pub(crate) fn add(&mut self, img: &RgbaImage, seconds: f64) -> Result<(), String> {
        let img = scaled(img, self.size);
        self.end += seconds;
        match &mut self.to {
            To::Folder { next } => {
                let p = picture_path(&self.path, *next);
                *next += 1;
                let file = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&p)
                    .map_err(|e| format!("{}: {e}", p.display()))?;
                img.write_to(&mut std::io::BufWriter::new(file), image::ImageFormat::Png)
                    .map_err(|e| format!("{}: {e}", p.display()))
            }
            To::Gif(gif) => {
                // Viewers play less than 2 hundredths as 10.
                let cs = units(self.end, 100.0, self.shown).max(2);
                self.shown += cs;
                let delay = image::Delay::from_numer_denom_ms(cs as u32 * 10, 1);
                gif.encode_frame(image::Frame::from_parts(img, 0, 0, delay)).map_err(|e| format!("{}: {e}", self.path.display()))
            }
            #[cfg(not(target_arch = "wasm32"))]
            To::Video { ffmpeg, fps } => {
                use std::io::Write;
                let n = units(self.end, *fps, self.shown);
                self.shown += n;
                let Some(to) = ffmpeg.stdin.as_mut() else { return Err("ffmpeg was closed".into()) };
                // (it ended early: `finish` has its reason)
                (0..n).try_for_each(|_| to.write_all(&img)).map_err(|e| format!("ffmpeg: {e}"))
            }
        }
    }

    pub(crate) fn finish(self) -> Result<(), String> {
        #[cfg(not(target_arch = "wasm32"))]
        if let To::Video { ffmpeg, .. } = self.to {
            // (closes its input, then waits)
            let out = ffmpeg.wait_with_output().map_err(|e| format!("ffmpeg: {e}"))?;
            if !out.status.success() {
                let why = String::from_utf8_lossy(&out.stderr);
                return Err(format!("{}: ffmpeg failed: {}", self.path.display(), why.trim()));
            }
        }
        Ok(())
    }
}

/// Asks for the whole frame being drawn, GUI included. It comes back at the
/// start of the next one (`deliver`).
pub(crate) fn shoot(ctx: &egui::Context) -> Readback {
    let (tx, rx) = std::sync::mpsc::channel();
    ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::new(Shot(tx))));
    rx
}

struct Shot(std::sync::mpsc::Sender<Result<Pixels, String>>);

/// Hands over the frames `shoot` asked for.
pub(crate) fn deliver(ctx: &egui::Context) {
    ctx.input(|i| {
        for e in &i.raw.events {
            let egui::Event::Screenshot { user_data, image, .. } = e else { continue };
            let Some(Shot(tx)) = user_data.data.as_ref().and_then(|d| d.downcast_ref()) else { continue };
            let [w, h] = image.size;
            let _ = tx.send(if w == 0 || h == 0 {
                Err("Nothing is drawn in this run (--no-render)".into())
            } else {
                Ok((w as u32, h as u32, image.as_raw().to_vec()))
            });
        }
    });
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use film::{Clip, Record};

#[cfg(not(target_arch = "wasm32"))]
mod film {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::mpsc::{sync_channel, SyncSender, TryRecvError};

    /// Pictures waiting for the writer: at most this many full-size ones are
    /// in memory, and the run waits for it rather than leave one out.
    const WAITING: usize = 4;

    /// Which pictures are due when.
    #[derive(Clone, Copy, Debug, PartialEq)]
    pub(super) struct Rate {
        pub fps: f64,
        /// How many in all.
        pub frames: usize,
    }

    impl Rate {
        /// On simulated time (`dt`) the nearest rate with a whole number of
        /// steps between two pictures: 25 a second at 1/60 gives 30.
        pub(super) fn new(fps: f64, seconds: Option<f64>, dt: Option<f64>) -> Rate {
            Self::new_for(fps, seconds, dt, false)
        }

        /// For GIFs (`gif = true`), viewers clamp frame delays below 20 ms
        /// (50 fps), so cap the capture rate at <= 50 fps before sampling so
        /// playback duration stays in sync with reported metadata.
        pub(super) fn new_for(fps: f64, seconds: Option<f64>, dt: Option<f64>, gif: bool) -> Rate {
            let max_fps = if gif { fps.min(50.0) } else { fps };
            let fps = match dt {
                Some(dt) => {
                    let raw = 1.0 / (dt * max_fps);
                    let every = if gif { raw.ceil() } else { raw.round() }.max(1.0);
                    1.0 / (dt * every)
                }
                None => max_fps,
            };
            Rate { fps, frames: seconds.map_or(usize::MAX, |s| ((s * fps).round() as usize).max(1)) }
        }

        /// How many are due by `t` seconds. (The hundredth of a frame: `t` is
        /// a sum of steps.)
        pub(super) fn due(&self, t: f64) -> usize {
            ((t * self.fps + 0.01).floor() as usize + 1).min(self.frames)
        }
    }

    /// A film being taken.
    pub(crate) struct Clip {
        save: Save,
        rate: Rate,
        /// Pictures due so far, each asked for or covered by an earlier one.
        taken: usize,
        /// Asked for: the picture and its number.
        asked: VecDeque<(usize, Readback)>,
        writer: Option<(SyncSender<(usize, RgbaImage)>, std::thread::JoinHandle<Result<(u32, u32), String>>)>,
        error: Option<String>,
    }

    impl Clip {
        /// `seconds`: how long (None: until `finish`).
        pub(crate) fn new(save: Save, fps: f64, seconds: Option<f64>) -> Result<Clip, String> {
            save.prepare()?;
            let rate = Rate::new_for(fps, seconds, rustudio_core::sim_clock::dt_f64(), matches!(save, Save::Gif(_)));
            let (tx, rx) = sync_channel::<(usize, RgbaImage)>(WAITING);
            let to = save.clone();
            let thread = std::thread::Builder::new()
                .name("rustudio-clip".into())
                .spawn(move || {
                    let mut out: Option<(Writer, (u32, u32))> = None;
                    let mut last: Option<RgbaImage> = None;
                    let mut next = 0;
                    for (i, img) in rx {
                        if out.is_none() {
                            let size = to.size(img.width(), img.height());
                            out = Some((Writer::open(&to, size, rate.fps)?, size));
                        }
                        let (w, _) = out.as_mut().unwrap();
                        while next < i {
                            w.add(last.as_ref().unwrap_or(&img), 1.0 / rate.fps)?;
                            next += 1;
                        }
                        w.add(&img, 1.0 / rate.fps)?;
                        next = i + 1;
                        last = Some(img);
                    }
                    let (w, size) = out.ok_or("no picture was drawn")?;
                    w.finish().map(|()| size)
                })
                .map_err(|e| format!("The recording thread didn't start: {e}"))?;
            Ok(Clip { save, rate, taken: 0, asked: VecDeque::new(), writer: Some((tx, thread)), error: None })
        }

        /// One frame, `t` seconds after the film's start: asks for its picture
        /// when one is due, and hands over those that came back.
        pub(crate) fn tick(&mut self, ctx: &egui::Context, t: f64) {
            self.collect();
            let due = self.rate.due(t);
            if due > self.taken {
                self.asked.push_back((due - 1, shoot(ctx)));
                self.taken = due;
            }
        }

        fn collect(&mut self) {
            while let Some((i, rx)) = self.asked.front() {
                let img = match rx.try_recv() {
                    Ok(p) => p.and_then(picture),
                    Err(TryRecvError::Empty) => return,
                    Err(TryRecvError::Disconnected) => Err("A frame didn't come back".into()),
                };
                match (img, &self.writer) {
                    // (a writer that stopped says why in `finish`)
                    (Ok(img), Some((tx, _))) => drop(tx.send((*i, img))),
                    (Err(e), _) => drop(self.error.get_or_insert(e)),
                    _ => {}
                }
                self.asked.pop_front();
            }
        }

        /// Every picture was asked for.
        pub(crate) fn full(&self) -> bool {
            self.taken >= self.rate.frames
        }

        /// Every picture asked for came back.
        pub(crate) fn landed(&mut self) -> bool {
            self.collect();
            self.asked.is_empty()
        }

        /// Writes the file: what it is, for an answer or `--result`.
        pub(crate) fn finish(mut self) -> Result<serde_json::Value, String> {
            self.collect();
            let (tx, thread) = self.writer.take().ok_or("already finished")?;
            drop(tx);
            let size = thread.join().unwrap_or_else(|_| Err("The recording thread stopped".into()));
            // (no picture came: the first one's error says why)
            let (w, h) = size.map_err(|e| self.error.clone().unwrap_or(e))?;
            if let Some(e) = self.error {
                return Err(e);
            }
            let path = std::path::absolute(self.save.path()).unwrap_or_else(|_| self.save.path().to_path_buf());
            Ok(serde_json::json!({
                "path": path.display().to_string(),
                "frames": self.taken,
                "fps": (self.rate.fps * 1000.0).round() / 1000.0,
                "seconds": (self.taken as f64 / self.rate.fps * 1000.0).round() / 1000.0,
                "size": [w, h],
            }))
        }
    }

    /// `--record FILE[@START[:SECONDS]]`, on the harness clock.
    pub struct Record {
        save: Save,
        start: f64,
        pub(crate) seconds: Option<f64>,
        pub(crate) fps: f64,
        /// What the run would have ended with meanwhile.
        pub(crate) ended: Option<&'static str>,
        clip: Option<Clip>,
    }

    impl Record {
        pub(crate) fn parse(spec: &str) -> Result<Record, String> {
            let times = |at: &str| -> Option<(f64, Option<f64>)> {
                let (start, len) = at.split_once(':').map_or((at, None), |(s, l)| (s, Some(l)));
                let ok = |v: &str| v.trim().parse::<f64>().ok().filter(|v| v.is_finite() && *v >= 0.0);
                Some((ok(start)?, len.map(ok).map_or(Some(None), |l| l.filter(|l| *l > 0.0).map(Some))?))
            };
            let (file, (start, seconds)) = match spec.rsplit_once('@') {
                Some((file, at)) => (file, times(at).ok_or_else(|| format!("can't read {spec:?} (FILE@START:SECONDS)"))?),
                None => (spec, (0.0, None)),
            };
            if file.is_empty() {
                return Err("a file is needed (.mp4, .webm, .gif, or a folder)".into());
            }
            let save = Save::of(file.into())?;
            Ok(Record { save, start, seconds, fps: 30.0, ended: None, clip: None })
        }

        /// Checks what can be checked before the run (ffmpeg, the folder).
        pub(crate) fn prepare(&self) -> Result<(), String> {
            self.save.prepare()
        }

        /// When the next picture is wanted, on the harness clock.
        pub(crate) fn next_picture(&self) -> f64 {
            if self.clip.is_some() { 0.0 } else { self.start }
        }

        /// One frame at `now`; true once every picture is back.
        pub(crate) fn tick(&mut self, ctx: &egui::Context, now: f64) -> Result<bool, String> {
            // (the same hundredth of a frame as `due`)
            let t = now - self.start;
            if t * self.fps < -0.01 {
                return Ok(false);
            }
            if self.clip.is_none() {
                self.clip = Some(Clip::new(self.save.clone(), self.fps, self.seconds)?);
            }
            let clip = self.clip.as_mut().unwrap();
            clip.tick(ctx, t.max(0.0));
            Ok(clip.full() && clip.landed())
        }

        pub(crate) fn finish(self) -> Result<serde_json::Value, String> {
            let start = self.start;
            self.clip.ok_or_else(|| format!("the run ended before {start} s, where the recording starts"))?.finish()
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::film::Rate;
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rustudio-clip-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn simulated_time_spaces_pictures_by_whole_steps() {
        let dt = 1.0 / 60.0;
        for (asked, fps, every) in [(30.0, 30.0, 2), (25.0, 30.0, 2), (60.0, 60.0, 1), (240.0, 60.0, 1), (10.0, 10.0, 6), (7.0, 60.0 / 9.0, 9)] {
            let r = Rate::new(asked, Some(600.0), Some(dt));
            assert!((r.fps - fps).abs() < 1e-9, "{asked}: {}", r.fps);
            // Ten minutes of steps, added up as the harness clock does.
            let (mut t, mut taken, mut steps) = (0.0, 0, Vec::new());
            for step in 0..36_000 {
                let due = r.due(t);
                assert!(due <= taken + 1, "{asked}: two pictures at step {step}");
                if due > taken {
                    steps.push(step);
                    taken = due;
                }
                t += dt;
            }
            assert_eq!(steps.len(), r.frames, "{asked}");
            assert!(steps.iter().enumerate().all(|(i, s)| *s == i * every), "{asked}: uneven");
        }
        // Real time keeps the rate, and makes up for a late frame.
        let r = Rate::new(25.0, Some(2.0), None);
        assert_eq!((r.fps, r.frames, r.due(0.0), r.due(0.5), r.due(9.0)), (25.0, 50, 1, 13, 50));
    }

    #[test]
    fn delays_follow_the_clock_and_do_not_drift() {
        let mut shown = 0;
        let cs: Vec<u64> = [0.333, 0.667, 1.0, 1.333].iter().map(|end| { let n = units(*end, 100.0, shown); shown += n; n }).collect();
        assert_eq!(cs, [33, 34, 33, 33]);
    }

    #[test]
    fn a_file_name_says_what_is_written() {
        assert_eq!(Save::of("a.GIF".into()), Ok(Save::Gif("a.GIF".into())));
        assert_eq!(Save::of("a.mp4".into()), Ok(Save::Video("a.mp4".into())));
        assert_eq!(Save::of("shots".into()), Ok(Save::Folder("shots".into())));
        assert!(Save::of("a.rbxl".into()).is_err());
        assert!(Record::parse("a.mp4@x").is_err() && Record::parse("a.mp4@1:0").is_err() && Record::parse("@1").is_err());
        assert_eq!(Record::parse("a.mp4@2:5").map(|r| r.seconds).unwrap(), Some(5.0));
    }

    /// Late pictures: the ones missed are the last one again.
    #[test]
    fn a_film_keeps_every_place_in_time() {
        let d = dir("film");
        let ctx = egui::Context::default();
        let mut clip = Clip::new(Save::Folder(d.clone()), 10.0, Some(0.6)).unwrap();
        let mut events = Vec::new();
        for (n, t) in [0.0, 0.1, 0.4, 0.5, 0.6].into_iter().enumerate() {
            let raw = egui::RawInput { events: std::mem::take(&mut events), ..Default::default() };
            let mut out = ctx.run_ui(raw, |ui| {
                deliver(ui.ctx());
                clip.tick(ui.ctx(), t);
            });
            out.textures_delta.clear();
            for c in out.viewport_output.values().flat_map(|v| &v.commands) {
                let egui::ViewportCommand::Screenshot(user_data) = c else { continue };
                let image = egui::ColorImage::filled([4, 2], egui::Color32::from_gray(n as u8 * 10));
                events.push(egui::Event::Screenshot { viewport_id: egui::ViewportId::ROOT, user_data: user_data.clone(), image: image.into() });
            }
        }
        assert!(clip.full() && clip.landed());
        let about = clip.finish().unwrap();
        assert_eq!((&about["frames"], &about["seconds"]), (&serde_json::json!(6), &serde_json::json!(0.6)));
        let gray: Vec<u8> = (0..6).map(|i| image::open(picture_path(&d, i)).unwrap().to_rgba8().get_pixel(0, 0).0[0]).collect();
        assert_eq!(gray, [0, 10, 10, 10, 20, 30]);
        assert!(Clip::new(Save::Folder(d.clone()), 10.0, None).is_err(), "earlier pictures aren't replaced");
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn folder_prepare_refuses_non_empty_folder_even_without_0000_png() {
        let d = dir("nonempty");
        let save = Save::Folder(d.clone());
        save.prepare().unwrap();
        // An existing empty folder (as left by Record::prepare before Clip::new) is allowed.
        save.prepare().unwrap();
        // A folder with 0001.png (and no 0000.png) must be refused so nothing is overwritten.
        std::fs::write(picture_path(&d, 1), b"keep").unwrap();
        assert!(save.prepare().is_err());
        assert_eq!(std::fs::read(picture_path(&d, 1)).unwrap(), b"keep");
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn gif_caps_rate_so_playback_duration_matches_reported_seconds() {
        // At dt = 1/60, a 60 fps GIF drops to 30 fps (every 2 steps, >= 20 ms/frame).
        let sim = Rate::new_for(60.0, Some(1.0), Some(1.0 / 60.0), true);
        assert!((sim.fps - 30.0).abs() < 1e-9 && sim.frames == 30);
        // Real-time 60 fps GIF caps at 50 fps (20 ms/frame) so 1.0 s plays in 1.0 s.
        let real = Rate::new_for(60.0, Some(1.0), None, true);
        assert!((real.fps - 50.0).abs() < 1e-9 && real.frames == 50);

        let d = dir("gif-sync");
        std::fs::create_dir_all(&d).unwrap();
        let gif_path = d.join("out.gif");
        let img = RgbaImage::from_pixel(4, 2, Rgba([10, 20, 30, 255]));
        let mut w = Writer::open(&Save::Gif(gif_path.clone()), (4, 2), real.fps).unwrap();
        for _ in 0..real.frames {
            w.add(&img, 1.0 / real.fps).unwrap();
        }
        w.finish().unwrap();
        use image::AnimationDecoder;
        let dec = image::codecs::gif::GifDecoder::new(std::io::BufReader::new(std::fs::File::open(&gif_path).unwrap())).unwrap();
        let total_ms: u32 = dec.into_frames().map(|f| {
            let (n, d) = f.unwrap().delay().numer_denom_ms();
            n / d
        }).sum();
        assert_eq!(total_ms, 1000);
        let _ = std::fs::remove_dir_all(d);
    }
}
