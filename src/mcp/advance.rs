//! `advance`: a run that stands still between calls (`Editor::mcp_hold`) goes
//! on for some game time, with input, pictures and a film on the way.

use std::path::PathBuf;
use std::sync::mpsc::TryRecvError;

use rustudio_core::time::{Duration, Instant};
use serde_json::{json, Value as J};

use super::exec::{num, path_arg, shot_result};
use super::server::ToolResult;
use super::{Op, Step};
use crate::app::Editor;
use crate::clip::{shoot, Clip, Pixels, Readback, Save};

/// How long a picture waits for what is in sight to load (as `screenshot`).
const LOAD: Duration = Duration::from_secs(20);

pub(crate) struct Advance {
    seconds: f64,
    /// The harness clock, the wall clock and the Output when it was asked.
    from: f64,
    asked: Instant,
    out_from: u64,
    timeout: Duration,
    /// The frame that was drawn last then: the first picture is of a new one.
    frame: u64,
    /// The pictures still to take, the next one last, and those taken.
    shots: Vec<f64>,
    taken: Vec<Shot>,
    shots_path: Option<PathBuf>,
    clip: Option<Clip>,
    /// Since when a picture has waited for what is in sight.
    loading: Option<Instant>,
    /// Whether the next frame goes on.
    going: bool,
    /// How far it came, once it is over.
    over: Option<f64>,
}

struct Shot {
    at: f64,
    /// Everything in sight had loaded.
    settled: bool,
    asked: Readback,
    came: Option<Result<Pixels, String>>,
}

impl Advance {
    pub(super) fn needs_time(&self) -> bool {
        self.going
    }

    /// When the next picture is wanted, on the harness clock.
    pub(super) fn next_picture(&self) -> Option<f64> {
        if self.clip.is_some() { Some(0.0) } else { self.shots.last().map(|at| self.from + at) }
    }
}

impl Editor {
    pub(super) fn mcp_advance(&mut self, a: &J) -> Result<Step, String> {
        if !self.mcp_steps_time() {
            return Err("advance works in a playtest started with rustudio_start_playtest (or another --headless --fixed-dt run). This window runs by itself: use send_input, or run_luau with task.wait.".into());
        }
        if self.game.play.is_none() {
            return Err("Play isn't running: call play first".into());
        }
        let seconds = num(a, "seconds").ok_or("seconds: a number")?.clamp(0.0, 3600.0);
        let mut shots = Vec::new();
        if let Some(arr) = a.get("shots").and_then(|s| s.as_array()) {
            for item in arr {
                let t = item.as_f64().filter(|t| t.is_finite()).ok_or("shots: numbers from 0 to seconds")?;
                shots.push(t);
            }
        }
        if shots.len() > 12 || shots.iter().any(|t| !(0.0..=seconds).contains(t)) {
            return Err(format!("shots: at most 12 times, from 0 to {seconds}"));
        }
        shots.sort_by(|a, b| b.total_cmp(a));
        let given = |k: &str| a.get(k).is_some_and(|v| !v.is_null());
        let shots_path = given("shots_path").then(|| path_arg(a, "shots_path")).transpose()?;
        if self.harness.run.no_render && (!shots.is_empty() || given("video")) {
            return Err("This run draws nothing (--no-render): start one that does for pictures".into());
        }
        let film = given("video").then(|| Save::of(path_arg(a, "video")?)).transpose()?;
        let from = self.harness.run.seconds().ok_or("The game's clock isn't running")?;
        let queued = self.harness.run.input.actions.len();
        if given("steps") {
            self.mcp_queue_input(a, from as f32)?;
        }
        let fps = num(a, "fps").unwrap_or(30.0).clamp(1.0, 60.0);
        let clip = film.map(|to| Clip::new(to, fps, Some(seconds))).transpose().inspect_err(|_| {
            // (nothing of a refused call happens)
            self.harness.run.input.actions.truncate(queued);
        })?;
        let timeout = Duration::from_secs_f64(num(a, "timeout").unwrap_or(50.0).clamp(1.0, 600.0));
        let advance = Advance {
            seconds,
            from,
            asked: Instant::now(),
            out_from: self.mcp.output.next,
            timeout,
            frame: self.game.frame_no,
            shots,
            taken: Vec::new(),
            shots_path,
            clip,
            loading: None,
            going: false,
            over: None,
        };
        Ok(Step::Wait(Op::Advance(Box::new(advance)), timeout + LOAD + LOAD))
    }

    pub(super) fn mcp_poll_advance(&mut self, ctx: &egui::Context, adv: &mut Advance) -> Option<ToolResult> {
        if self.game.frame_no == adv.frame {
            return None;
        }
        if adv.over.is_none() {
            self.mcp_advance_frame(ctx, adv);
        }
        let advanced = adv.over?;
        for s in adv.taken.iter_mut().filter(|s| s.came.is_none()) {
            s.came = match s.asked.try_recv() {
                Err(TryRecvError::Empty) => None,
                p => Some(p.unwrap_or_else(|_| Err("The frame didn't come back".into()))),
            };
        }
        if adv.taken.iter().any(|s| s.came.is_none()) || !adv.clip.as_mut().is_none_or(Clip::landed) {
            return None;
        }
        let mut body = json!({ "advanced": (advanced * 1e4).round() / 1e4 });
        if advanced + 1e-6 < adv.seconds {
            body["note"] = json!(match self.game.play {
                Some(_) => "The timeout came first: call again for the rest",
                None => "Play has ended",
            });
        }
        let mut content = Vec::new();
        let mut shots = Vec::new();
        let mut shot_error = false;
        for s in std::mem::take(&mut adv.taken) {
            let path = adv.shots_path.as_ref().map(|p| crate::run_harness::timed_shot_path(p, s.at as f32));
            let r = match s.came {
                Some(Ok((w, h, rgba))) => shot_result(w, h, rgba, path.as_deref(), s.settled),
                Some(Err(e)) => ToolResult::error(e),
                None => continue,
            };
            if r.is_error {
                shot_error = true;
                shots.push(json!({ "at": s.at, "error": r.summary() }));
            } else {
                shots.push(json!({ "at": s.at, "picture": r.summary() }));
                content.extend(r.content.into_iter().filter(|c| c["type"] == "image"));
            }
        }
        if !shots.is_empty() {
            body["shots"] = json!(shots);
        }
        if let Some(clip) = adv.clip.take() {
            match clip.finish() {
                Ok(v) => body["video"] = v,
                Err(e) => body["video_error"] = json!(e),
            }
        }
        let wall = adv.asked.elapsed().as_secs_f64();
        body["wall_seconds"] = json!((wall * 100.0).round() / 100.0);
        body["game_time"] = json!(self.game.play.as_ref().map(|p| (p.time * 1e4).round() / 1e4));
        body["output"] = json!(self.mcp.output.text_since(adv.out_from, 400));
        body["output_next"] = json!(self.mcp.output.next);
        let mut r = ToolResult::json(&body);
        r.is_error = shot_error || body.get("video_error").is_some();
        content.append(&mut r.content);
        r.content = content;
        Some(r)
    }

    /// The end of a frame drawn for it: takes the pictures due now, and says
    /// whether the next frame goes on.
    fn mcp_advance_frame(&mut self, ctx: &egui::Context, adv: &mut Advance) {
        let t = self.harness.run.seconds().unwrap_or(adv.from) - adv.from;
        // (a sum of steps)
        const EPS: f64 = 1e-6;
        let due = adv.shots.last().is_some_and(|at| *at <= t + EPS);
        if due || adv.clip.is_some() && t < EPS {
            let ready = self.mcp_view_ready();
            if !ready && adv.loading.get_or_insert_with(Instant::now).elapsed() < LOAD {
                adv.going = false;
                return;
            }
            adv.loading = None;
            while adv.shots.last().is_some_and(|at| *at <= t + EPS) {
                let at = adv.shots.pop().unwrap_or(t);
                adv.taken.push(Shot { at, settled: ready, asked: shoot(ctx), came: None });
            }
        }
        if let Some(clip) = &mut adv.clip {
            clip.tick(ctx, t);
        }
        let end = t + EPS >= adv.seconds || adv.asked.elapsed() > adv.timeout || self.game.play.is_none();
        adv.going = !end;
        if end {
            adv.over = Some(t);
        }
    }
}
