//! The frame rate of the player's own window.
//!
//! It follows the display (vsync) unless `RUSTUDIO_PERF_FPS` asks for another
//! rate, in the editor frame limit's words: `unlimited`, or a number of frames
//! a second. Only the variable counts here. The editor's saved limit is the
//! editor's: a game isn't played uncapped because someone once set it there.
//!
//! Four things hold a frame back besides its own work, and each is lifted:
//! the present mode, Wayland's frame callbacks (winit keeps a redraw until the
//! compositor asks for one), the headless loop's timer, and the least time
//! between two steps of a client on its own thread (play_local_clients.rs). A
//! window that isn't shown still stops, as the compositor no longer answers,
//! and RunService:setThrottleFramerateEnabled still holds.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use eframe::egui_wgpu::{self, wgpu::PresentMode, winit::PresentStage};
use rustudio_core::rustudio_settings::{self, FpsLimit};
use rustudio_core::time::{Duration, Instant};

/// The rate `RUSTUDIO_PERF_FPS` asks for; Display when it is unset. Text it
/// can't read is said on stderr and leaves the display's rate.
pub(crate) fn asked() -> FpsLimit {
    match rustudio_settings::fps_limit_env() {
        None => FpsLimit::Display,
        Some(Ok(limit)) => limit,
        Some(Err(text)) => {
            eprintln!("RUSTUDIO_PERF_FPS: can't read {text:?} (display, unlimited, or a number such as 240)");
            FpsLimit::Display
        }
    }
}

/// The present mode the window asks for. `measuring`: a bench or a fixed
/// clock, which already runs without vsync. The surface may lack Mailbox:
/// egui-wgpu then takes the next best (`root_present_mode`).
pub(crate) fn present_mode(limit: FpsLimit, measuring: bool) -> PresentMode {
    match limit {
        FpsLimit::Unlimited | FpsLimit::Cap(_) => PresentMode::Mailbox,
        FpsLimit::Display if measuring => PresentMode::AutoNoVsync,
        FpsLimit::Display => PresentMode::AutoVsync,
    }
}

/// How long a headless frame lasts at least; `display` is its display's.
pub(crate) fn headless_period(limit: FpsLimit, display: Duration) -> Duration {
    match limit {
        FpsLimit::Display => display,
        FpsLimit::Unlimited => Duration::ZERO,
        FpsLimit::Cap(fps) => cap_period(fps),
    }
}

/// Between two frames at `millihertz`.
pub fn frame_period(millihertz: u32) -> Duration {
    Duration::from_nanos(1_000_000_000_000u64 / u64::from(millihertz.max(1)))
}

fn cap_period(fps: f32) -> Duration {
    frame_period((fps * 1000.0).round() as u32)
}

/// Phase-locked frame deadline so timer wakeup slack doesn't accumulate across
/// frames, while re-anchoring after an idle gap, early input redraw, or overrun
/// so no catch-up burst runs.
pub fn next_paced_deadline(prev: Option<Instant>, now: Instant, period: Duration) -> Instant {
    match prev {
        Some(due) if now >= due && now.saturating_duration_since(due) < period => due + period,
        _ => now + period,
    }
}

/// The installed limit's frame time: zero for Unlimited.
static PERIOD: OnceLock<Duration> = OnceLock::new();

/// Whether `RUSTUDIO_PERF_FPS` sets this player's frame rate.
pub(crate) fn from_variable() -> bool {
    PERIOD.get().is_some()
}

/// Lifts what holds frames back for `limit`, before a window opens. Nothing
/// for Display.
pub(crate) fn install(limit: FpsLimit) {
    if limit == FpsLimit::Display {
        return;
    }
    let _ = PERIOD.set(headless_period(limit, Duration::ZERO));
    egui_wgpu::winit::set_root_without_vsync(true);
    egui_wgpu::winit::set_present_observer(observe);
}

/// What came of `install`, once the window has a surface: whether it is a
/// warning, and the line for Output. None without a limit, and after the first.
pub(crate) fn report() -> Option<(bool, String)> {
    static SAID: AtomicBool = AtomicBool::new(false);
    let period = *PERIOD.get()?;
    let mode = egui_wgpu::winit::root_present_mode_in_use()?;
    if SAID.swap(true, Ordering::Relaxed) {
        return None;
    }
    Some(outcome(period, mode))
}

fn outcome(period: Duration, mode: PresentMode) -> (bool, String) {
    let rate = if period.is_zero() { "unlimited".to_owned() } else { format!("at most {:.0} a second", 1.0 / period.as_secs_f64()) };
    if matches!(mode, PresentMode::Mailbox | PresentMode::Immediate) {
        (false, format!("Frame rate: {rate}, without waiting for the display (RUSTUDIO_PERF_FPS, {mode:?})"))
    } else {
        (true, format!("Frame rate: this display offers no mode without vsync ({mode:?} it is), so RUSTUDIO_PERF_FPS can't go past its refresh rate"))
    }
}

/// Sees each painted frame: the first lifts Wayland's hold, and a capped
/// rate waits after each until the next may begin. Waiting here, not before
/// the paint, shows the frame at once and reads the next one's input fresh.
fn observe(stage: PresentStage, window: &winit::window::Window, _: &egui_wgpu::RenderState) {
    match stage {
        PresentStage::Present => {
            static LIFTED: AtomicBool = AtomicBool::new(false);
            if !LIFTED.swap(true, Ordering::Relaxed) {
                lift_frame_callbacks(window);
            }
        }
        PresentStage::Presented => {
            static DUE: Mutex<Option<Instant>> = Mutex::new(None);
            let Some(period) = PERIOD.get().copied().filter(|p| !p.is_zero()) else { return };
            let mut due = DUE.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(wait) = due.and_then(|d| d.checked_duration_since(Instant::now())) {
                std::thread::sleep(wait);
            }
            *due = Some(next_paced_deadline(*due, Instant::now(), period));
        }
        _ => {}
    }
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
fn lift_frame_callbacks(window: &winit::window::Window) {
    use winit::platform::wayland::WindowExtWayland;
    window.set_max_frame_callbacks_in_flight(0);
}

#[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
fn lift_frame_callbacks(_: &winit::window::Window) {}

#[cfg(test)]
mod tests {
    use super::*;
    use egui_wgpu::winit::root_present_mode;

    /// Without the variable the window asks for what it always did.
    #[test]
    fn the_display_sets_the_rate_unless_another_is_asked_for() {
        assert_eq!(present_mode(FpsLimit::Display, false), PresentMode::AutoVsync);
        assert_eq!(present_mode(FpsLimit::Display, true), PresentMode::AutoNoVsync);
        for limit in [FpsLimit::Unlimited, FpsLimit::Cap(240.0)] {
            assert_eq!(present_mode(limit, false), PresentMode::Mailbox);
        }
        let display = Duration::from_millis(16);
        assert_eq!(headless_period(FpsLimit::Display, display), display);
        assert_eq!(headless_period(FpsLimit::Unlimited, display), Duration::ZERO);
        assert_eq!(headless_period(FpsLimit::Cap(240.0), display), Duration::from_nanos(4_166_666));
    }

    /// Mailbox, else Immediate, else vsync; the editor's Mailbox request,
    /// which paces itself, still falls back to vsync and never tears.
    #[test]
    fn an_uncapped_window_takes_the_best_mode_its_surface_has() {
        use PresentMode::{AutoVsync, Fifo, FifoRelaxed, Immediate, Mailbox};
        let all = [Fifo, FifoRelaxed, Immediate, Mailbox];
        let uncapped = |offered: &[PresentMode]| root_present_mode(Mailbox, offered, true);
        assert_eq!(uncapped(&all), Mailbox);
        assert_eq!(uncapped(&[Fifo, FifoRelaxed, Immediate]), Immediate);
        assert_eq!(uncapped(&[Fifo]), Fifo);
        assert_eq!(root_present_mode(Mailbox, &[Fifo, FifoRelaxed, Immediate], false), FifoRelaxed);
        assert_eq!(root_present_mode(Mailbox, &[Fifo, Immediate], false), Fifo);
        assert_eq!(root_present_mode(AutoVsync, &all, false), AutoVsync);
    }

    /// A display without such a mode is said to be the limit, as a warning.
    #[test]
    fn a_surface_that_waits_for_vsync_is_a_warning() {
        let unlimited = |mode| outcome(Duration::ZERO, mode);
        assert!(!unlimited(PresentMode::Mailbox).0);
        assert!(!unlimited(PresentMode::Immediate).0);
        let (warning, line) = unlimited(PresentMode::Fifo);
        assert!(warning && line.contains("no mode without vsync"), "{line}");
        let (_, line) = outcome(cap_period(240.0), PresentMode::Mailbox);
        assert!(line.contains("at most 240 a second"), "{line}");
    }

    /// What a second of play does doesn't depend on how many steps it took:
    /// most steps at 1000 a second hold no 240 Hz world tick at all.
    #[test]
    fn play_goes_the_same_at_a_thousand_steps_a_second() {
        use rustudio_engine::runtime::{RunMode, Side};
        let measure = |hz: f32| {
            let mut game = crate::game::Game::new(None);
            let dt = 1.0 / hz;
            game.fixed_dt = Some(dt);
            let ws = game.doc.workspace().unwrap();
            let at = rbx_dom_weak::types::Vector3::new(0.0, -1.0, 0.0);
            game.doc.dom.insert(
                ws,
                rbx_dom_weak::InstanceBuilder::new("Part")
                    .with_property("Anchored", true)
                    .with_property("Size", rbx_dom_weak::types::Vector3::new(200.0, 2.0, 200.0))
                    .with_property("CFrame", rbx_dom_weak::types::CFrame::new(at, rbx_dom_weak::types::Matrix3::identity())),
            );
            game.start_play(RunMode::Play, &mut (), false, None);
            let ctx = egui::Context::default();
            let run = |game: &mut crate::game::Game, seconds: f32| {
                for _ in 0..(seconds * hz).round() as u32 {
                    game.play_tick(&ctx, dt, &mut (), true, false);
                }
            };
            run(&mut game, 1.0);
            let error = game.run_luau(Side::Client, r#"
                local run = game:GetService("RunService")
                local character = game:GetService("Players").LocalPlayer.Character
                local root, humanoid = character.HumanoidRootPart, character.Humanoid
                _G.heartbeat = 0
                run.Heartbeat:Connect(function(dt) assert(dt > 0) _G.heartbeat += dt end)
                task.spawn(function()
                    local t = time()
                    task.wait(0.25)
                    _G.waited = time() - t
                end)
                humanoid:MoveTo(root.Position + Vector3.new(0, 0, -60))
                task.delay(0.3, function()
                    local z, t = root.Position.Z, time()
                    task.wait(0.4)
                    _G.speed = (z - root.Position.Z) / (time() - t)
                    local y = root.Position.Y
                    _G.height = 0
                    run.PostSimulation:Connect(function() _G.height = math.max(_G.height, root.Position.Y - y) end)
                    humanoid.Jump = true
                end)
            "#);
            assert_eq!(error, None);
            run(&mut game, 1.25);
            let mut read = |name: &str| -> f32 {
                let error = game.run_luau(Side::Client, &format!("error('=' .. tostring(_G.{name}), 0)")).unwrap();
                error.rsplit('=').next().and_then(|v| v.trim().parse().ok()).unwrap_or_else(|| panic!("{name}: {error}"))
            };
            ["heartbeat", "waited", "speed", "height"].map(|n| read(n))
        };
        let (usual, fast) = (measure(60.0), measure(1000.0));
        for (i, within) in [0.02, 0.02, 0.1, 0.1].into_iter().enumerate() {
            assert!((usual[i] - fast[i]).abs() <= within, "60 a second {usual:?}, 1000 a second {fast:?}");
        }
        assert!(fast[2] > 15.0 && fast[3] > 6.0, "{fast:?}");
    }

    #[test]
    fn paced_deadline_keeps_grid_without_catchup_burst() {
        let t0 = Instant::now();
        let period = frame_period(144_000);
        let d1 = next_paced_deadline(None, t0, period);
        assert_eq!(d1, t0 + period);
        // Slightly late wakeup stays on the grid instead of drifting forward.
        let d2 = next_paced_deadline(Some(d1), d1 + Duration::from_micros(300), period);
        assert_eq!(d2, t0 + period * 2);
        // Idle gap (> 1 period late) re-anchors instead of bursting.
        let after_idle = d2 + period * 3;
        assert_eq!(next_paced_deadline(Some(d2), after_idle, period), after_idle + period);
        // Early input-driven redraw re-anchors forward from now.
        let early = d2 - Duration::from_millis(2);
        assert_eq!(next_paced_deadline(Some(d2), early, period), early + period);
    }
}
