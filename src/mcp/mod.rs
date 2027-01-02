//! Rustudio's built-in MCP server (round 19): an AI agent drives a window
//! that is already open — edit mode, Play, a live Team Create session —
//! without restarting it.
//!
//! - **Transport** (server.rs): Streamable HTTP on 127.0.0.1, a bearer
//!   token, one port per window (44755 and up). `rustudio mcp` (bridge.rs)
//!   is a stdio server that finds the open windows (sessions.rs) and
//!   forwards to one, for clients that start their servers themselves. It
//!   can also start a run without a window (child.rs), which only it reaches.
//! - **Tools** (tools.rs, exec.rs): the place tree, properties, scripts,
//!   Luau with return values in the edit / server / client DataModels,
//!   projects and models applied, plugins loaded at runtime, Play / Stop and
//!   input, screenshots and recordings, Output with a cursor, place files, Team Create
//!   status / drafts / waiting.
//! - **Safety**: localhost only, the token, tool groups the person turns
//!   on in the panel (live Team Create writes off by default), optional
//!   confirmation in the editor, and errors rather than partial writes.
//! - **UI** (ui.rs): the MCP button beside Collaborate (status at a glance)
//!   and its panel; the settings persist (settings.rs).
//!
//! Calls arrive on connection threads and run on the UI thread between
//! frames (`Editor::mcp_tick`, at the end of every frame, or from the event
//! loop while the window is hidden and gets no frames): most answer at once,
//! the rest (yielding Luau, Play, screenshots, loads, waits) are polled each
//! tick until done.
//!
//! What a call lets the game do is measured on the run's clock (sim_clock.rs),
//! so under `--fixed-dt` a key held a second is held a simulated one. Limits
//! that only keep a call from hanging are wall time (`wall_limit`). A
//! `--headless --fixed-dt` run that MCP drives stands still between calls
//! (`Editor::mcp_hold`).

#[cfg(not(target_arch = "wasm32"))]
mod advance;
#[cfg(not(target_arch = "wasm32"))]
mod badges;
#[cfg(not(target_arch = "wasm32"))]
pub mod bridge;
#[cfg(not(target_arch = "wasm32"))]
pub mod ctl;
mod bee;
#[cfg(not(target_arch = "wasm32"))]
mod child;
mod exec;
mod import;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use exec::base64;
#[cfg(unix)]
pub(crate) use exec::NOT_DRAWN;
#[cfg(not(target_arch = "wasm32"))]
mod monetization;
#[cfg(not(target_arch = "wasm32"))]
pub mod native_relay;
#[cfg(not(target_arch = "wasm32"))]
pub mod project_apply;
mod record;
pub mod server;
#[cfg(not(target_arch = "wasm32"))]
pub mod sessions;
pub mod settings;
pub mod tools;
pub mod tree;
pub mod ui;
#[cfg(not(target_arch = "wasm32"))]
mod upload_source;
#[cfg(target_arch = "wasm32")]
pub mod web_transport;
#[cfg(any(target_os = "ios", target_os = "android"))]
pub use native_relay as web_transport;

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::mpsc::Receiver;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, Mutex};

use rustudio_core::log::{Level, LogLine};
use rustudio_core::time::{Duration, Instant};
use serde_json::{json, Value as J};

#[cfg(not(target_arch = "wasm32"))]
use server::{Server, Shared};
use server::{Job, ReplySink, ToolResult};
use settings::{Confirm, Group, McpSettings};

/// Calls kept in the activity log.
const ACTIVITY: usize = 200;
/// Output lines kept for read_output.
const OUTPUT_KEEP: usize = 20_000;
/// How long a call waits for the person to allow it.
const CONFIRM_TIMEOUT: Duration = Duration::from_secs(120);
#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
const MAX_AUTH_REQUESTS: usize = 32;

/// Cuts `s` to at most `max` bytes on a character boundary and marks the cut.
/// `String::truncate` panics when the index falls inside a multi-byte character
/// (Thai, emoji), which tool arguments and results are full of.
pub(crate) fn clip_text(s: &mut String, max: usize) {
    if s.len() > max {
        s.truncate(s.floor_char_boundary(max));
        s.push('…');
    }
}

/// One call in the activity log.
pub struct Activity {
    pub id: u64,
    pub at: String,
    pub client: String,
    pub tool: String,
    pub args: String,
    /// None while running or waiting for the person.
    pub ok: Option<bool>,
    pub result: String,
    pub started: Instant,
    pub ms: Option<u128>,
}

/// A stored Output line with its cursor.
pub struct OutLine {
    pub seq: u64,
    pub at: String,
    pub level: Level,
    /// "print", "info", "warn" or "error", as the Output panel colours it.
    pub kind: &'static str,
    pub text: String,
}

/// The Output panel's lines with stable sequence numbers (the panel's own
/// list is trimmed and cleared).
#[derive(Default)]
pub struct OutputMirror {
    pub lines: VecDeque<OutLine>,
    pub next: u64,
    /// Lines of the game log consumed, counting trimmed ones.
    seen: usize,
    last: Option<(String, String)>,
}

impl OutputMirror {
    pub fn sync(&mut self, log: &[LogLine], drained: usize) {
        let rel = self.seen.checked_sub(drained);
        let follows = rel.is_some_and(|rel| {
            rel <= log.len() && (rel == 0 || self.last.as_ref().is_some_and(|(at, t)| log[rel - 1].at == *at && log[rel - 1].text == *t))
        });
        // Cleared (or trimmed past what was seen): everything there is new.
        let start = if follows { rel.unwrap_or(0) } else { 0 };
        for l in &log[start..] {
            let kind = match crate::output_panel::parse(l).kind {
                crate::output_panel::Kind::Print => "print",
                crate::output_panel::Kind::Info => "info",
                crate::output_panel::Kind::Warn => "warn",
                crate::output_panel::Kind::Error => "error",
                crate::output_panel::Kind::System => "system",
            };
            self.lines.push_back(OutLine { seq: self.next, at: l.at.clone(), level: l.level, kind, text: l.text.clone() });
            self.next += 1;
        }
        while self.lines.len() > OUTPUT_KEEP {
            self.lines.pop_front();
        }
        self.seen = drained + log.len();
        self.last = log.last().map(|l| (l.at.clone(), l.text.clone()));
    }

    /// Lines from `seq` on.
    pub fn since(&self, seq: u64) -> impl Iterator<Item = &OutLine> {
        let first = self.lines.front().map_or(0, |l| l.seq);
        let skip = seq.saturating_sub(first) as usize;
        self.lines.iter().skip(skip)
    }

    pub fn text_since(&self, seq: u64, max: usize) -> Vec<String> {
        let mut v: Vec<String> = self.since(seq).map(|l| l.text.clone()).collect();
        if v.len() > max {
            let cut = v.len() - max;
            v.drain(..cut);
            v.insert(0, format!("… {cut} earlier lines"));
        }
        v
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct UploadMeta {
    pub display_name: String,
    pub description: String,
    pub asset_type: &'static str,
    pub kind: crate::asset_manager::AssetKind,
    pub group_id: Option<u64>,
    pub user_id: u64,
    pub updated: bool,
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct BatchUploadEntry {
    pub file: PathBuf,
    pub display_name: String,
    pub description: String,
    pub asset_type: &'static str,
    pub kind: crate::asset_manager::AssetKind,
    pub updated: bool,
    pub ms: u128,
    pub result: Result<rustudio_account::cloud::UploadedAsset, String>,
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct BatchUploadOutcome {
    pub entries: Vec<BatchUploadEntry>,
    pub skipped: Vec<String>,
    pub elapsed_s: f64,
    pub group_id: Option<u64>,
    pub user_id: u64,
    pub manifest_path: Option<PathBuf>,
}

/// Restores the global profiler and Luau script profiler settings when an MCP
/// capture finishes, times out, or is cancelled.
pub(crate) struct ProfileGuard {
    active: bool,
    prev_cfg: rustudio_core::profiler::Config,
    was_paused: bool,
    scripts_changed: bool,
    prev_script_live: bool,
    prev_script_recording: bool,
    prev_script_exact: bool,
    prev_sample_hz: u32,
}

impl ProfileGuard {
    pub(crate) fn new(
        prev_cfg: rustudio_core::profiler::Config,
        was_paused: bool,
        scripts_changed: bool,
        prev_script_live: bool,
        prev_script_recording: bool,
        prev_script_exact: bool,
        prev_sample_hz: u32,
    ) -> Self {
        Self {
            active: true,
            prev_cfg,
            was_paused,
            scripts_changed,
            prev_script_live,
            prev_script_recording,
            prev_script_exact,
            prev_sample_hz,
        }
    }

    pub(crate) fn restore(&mut self) {
        if !self.active {
            return;
        }
        self.active = false;
        if self.scripts_changed {
            if !self.prev_script_recording {
                rustudio_engine::script_profiler::stop_recording();
            }
            rustudio_engine::script_profiler::set_exact(self.prev_script_exact);
            rustudio_engine::script_profiler::set_live(self.prev_script_live);
            rustudio_engine::script_profiler::set_sample_hz(self.prev_sample_hz);
        }
        rustudio_core::profiler::set_config(self.prev_cfg.clone());
        if self.was_paused {
            rustudio_core::profiler::pause();
        } else {
            rustudio_core::profiler::resume();
        }
        rustudio_core::profiler::disable();
    }
}

impl Drop for ProfileGuard {
    fn drop(&mut self) {
        self.restore();
    }
}

pub(crate) enum Op {
    /// Luau running; `side` None = the edit DataModel.
    /// `done`: the outcome and frames since (prints arrive a frame or two later).
    Eval { side: Option<rustudio_engine::runtime::Side>, id: u64, out_from: u64, done: Option<(J, u32)> },
    Shot {
        save: Option<PathBuf>,
        requested: bool,
        settled: bool,
        asked: Instant,
        /// The pictures counted (`Mcp::views`) when asked: the shot is one
        /// drawn after them, so a camera moved in the same call (frame_shot)
        /// is in it.
        after: u64,
        /// `frame_shot`: the editor camera was put somewhere for it.
        aimed: bool,
        #[cfg(target_arch = "wasm32")]
        readback: Option<Receiver<Result<(u32, u32, Vec<u8>), String>>>,
    },
    /// `shot_path`: one frame per camera pose into `dir`; `next` is the pose
    /// on screen, saved once two frames are drawn after `after`.
    #[cfg(not(target_arch = "wasm32"))]
    ShotPath { poses: Vec<(glam::Vec3, glam::Vec3)>, dir: PathBuf, next: usize, after: u64 },
    /// `record_view`: pictures of the 3D view over time.
    Record(Box<record::Recording>),
    /// `out_from`: the Output when it was asked.
    Play { want: bool, out_from: u64 },
    /// `send_input`; pad: it drives the Controller Emulator meanwhile.
    Input { until: f32, pad: bool },
    /// `advance`: the game going on for a while, with pictures of it.
    #[cfg(not(target_arch = "wasm32"))]
    Advance(Box<advance::Advance>),
    /// A place opening (live: a Team Create join).
    Load { live: bool, frames: u32 },
    /// A local model, image or sound decoding on a background thread; pasted
    /// into document `doc_id` when it is done.
    Import { rx: Receiver<Result<rbx_dom_weak::WeakDom, String>>, parent: rbx_dom_weak::types::Ref, doc_id: u64, name: String },
    /// `failed_before`: the session's sync_failed when the wait began.
    TcWait { quiet: f32, out_from: u64, failed_before: bool },
    /// Asset upload running on a background thread.
    #[cfg(not(target_arch = "wasm32"))]
    Upload { rx: Receiver<Result<rustudio_account::cloud::UploadedAsset, String>>, meta: UploadMeta },
    /// Batch asset upload running in a worker pool on background threads.
    #[cfg(not(target_arch = "wasm32"))]
    UploadBatch { rx: Receiver<BatchUploadOutcome> },
    /// Generic background JSON operation (Roblox Badges API, etc.).
    #[cfg(not(target_arch = "wasm32"))]
    BgJson { rx: Receiver<Result<J, String>>, label: &'static str },
    /// Live MicroProfiler + optional Script Profiler recording.
    Profile {
        started: Instant,
        duration: Duration,
        top: usize,
        spikes: usize,
        save_path: Option<PathBuf>,
        capture_scripts: bool,
        guard: ProfileGuard,
    },
    /// One-shot Pixel Path Inspector capture.
    PixelInspect {
        uv: [f32; 2],
        include_shader_probe: bool,
        requested: bool,
        start_seq: u64,
    },
}

#[cfg(not(target_arch = "wasm32"))]
impl Op {
    /// Whether the game goes on while this is waited for, in a run that stands
    /// still between calls. Not for what only draws, reads or writes.
    fn needs_time(&self) -> bool {
        match self {
            Op::Eval { done, .. } => done.is_none(),
            Op::Record(r) => r.needs_time(),
            Op::Advance(a) => a.needs_time(),
            Op::Play { .. } | Op::Input { .. } | Op::Profile { .. } => true,
            _ => false,
        }
    }

    /// When the next picture is wanted for it, on the harness clock.
    fn next_picture(&self) -> Option<f64> {
        match self {
            Op::Eval { .. } | Op::Play { .. } | Op::Input { .. } => None,
            Op::Advance(a) => a.next_picture(),
            _ => Some(0.0),
        }
    }
}

/// The wall time a call may take that lets the game go on for `game` seconds,
/// `spare` more in real time. A simulated second takes what the machine needs
/// for it.
fn wall_limit(game: f64, spare: u64) -> Duration {
    let game = if rustudio_core::sim_clock::on() { game * 20.0 } else { game };
    Duration::from_secs_f64(game) + Duration::from_secs(spare)
}

pub(crate) struct Pending {
    pub reply: ReplySink,
    pub act: u64,
    pub op: Op,
    pub deadline: Instant,
}

pub struct Mcp {
    pub settings: McpSettings,
    /// Where the settings are kept (None: this run doesn't keep them).
    #[cfg(not(target_arch = "wasm32"))]
    settings_file: Option<PathBuf>,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) server: Option<Server>,
    #[cfg(not(target_arch = "wasm32"))]
    shared: Arc<Mutex<Shared>>,
    /// The bridge that started this run, in the server's stead.
    #[cfg(not(target_arch = "wasm32"))]
    child: Option<child::Calls>,
    #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
    pub(crate) web: Option<web_transport::WebTransport>,
    #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
    pub(crate) auth_requests: VecDeque<web_transport::PendingAuth>,
    /// Why the server isn't listening (port taken, …).
    pub error: Option<String>,
    pub activity: VecDeque<Activity>,
    pub(crate) pending: Vec<Pending>,
    /// Calls waiting for the person: (job, activity id, asked at).
    pub(crate) confirm: VecDeque<(Job, u64, Instant)>,
    pub panel_open: bool,
    pub tab: ui::Tab,
    pub output: OutputMirror,
    pub(crate) views: exec::DrawnViews,
    next_id: u64,
    /// The person allowed every call until the window closes.
    pub allow_all: bool,
    started: bool,
    /// `RUSTUDIO_MCP=<port>`: on for this run whatever the settings say.
    pub(crate) env_port: Option<u16>,
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    session_file: Option<PathBuf>,
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    session_json: String,
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    session_t: Option<Instant>,
    /// (document id, revision) and when it last changed: edits reach a live
    /// server the frame the document changes, so this is when the last one
    /// was sent.
    pub(crate) doc_rev: (u64, u64, Instant),
    /// A call works on the edit place while Play runs (exec.rs
    /// `mcp_in_edit_place`): `game.doc` is that place until it returns.
    in_edit_place: bool,
}

impl Default for Mcp {
    fn default() -> Self {
        Mcp {
            settings: McpSettings::default(),
            #[cfg(not(target_arch = "wasm32"))]
            settings_file: None,
            #[cfg(not(target_arch = "wasm32"))]
            server: None,
            #[cfg(not(target_arch = "wasm32"))]
            shared: Arc::new(Mutex::new(Shared::default())),
            #[cfg(not(target_arch = "wasm32"))]
            child: None,
            #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
            web: None,
            #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
            auth_requests: VecDeque::new(),
            error: None,
            activity: VecDeque::new(),
            pending: Vec::new(),
            confirm: VecDeque::new(),
            panel_open: false,
            tab: ui::Tab::Settings,
            output: OutputMirror::default(),
            views: Default::default(),
            next_id: 1,
            allow_all: false,
            started: false,
            env_port: None,
            #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
            session_file: None,
            #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
            session_json: String::new(),
            #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
            session_t: None,
            doc_rev: (0, 0, Instant::now()),
            in_edit_place: false,
        }
    }
}

impl Drop for Mcp {
    fn drop(&mut self) {
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        if let Some(f) = self.session_file.take() {
            let _ = std::fs::remove_file(f);
        }
    }
}

impl Mcp {
    /// No call is still at work.
    pub(crate) fn idle(&self) -> bool {
        self.pending.is_empty()
    }

    /// Reads the settings kept in `file`.
    #[cfg(not(target_arch = "wasm32"))]
    fn load_settings(&mut self, file: Option<PathBuf>) {
        self.settings = McpSettings::load(file.as_deref());
        // A token or session id made now is kept, so a client's address and
        // token stay valid after a restart.
        if let Some(f) = &file {
            if self.settings.identity_unsaved(f) {
                let _ = self.settings.save(f);
            }
        }
        self.settings_file = file;
    }

    /// Reads the settings (once, at the first frame). `keep`: this run keeps
    /// settings (a person's run, not a test).
    fn init(&mut self, keep: bool) {
        if self.started {
            return;
        }
        self.started = true;
        #[cfg(not(target_arch = "wasm32"))]
        {
            let file = if keep || std::env::var_os("RUSTUDIO_MCP_SETTINGS").is_some() { settings::path() } else { None };
            self.load_settings(file);
            self.env_port = std::env::var("RUSTUDIO_MCP").ok().and_then(|v| match v.trim() {
                "" | "0" => None,
                "1" => Some(self.settings.port),
                p => p.parse().ok(),
            });
            // RUSTUDIO_MCP_PANEL=1 | settings | connect | activity: the panel
            // open from the start, on that page (screenshots).
            if let Ok(v) = std::env::var("RUSTUDIO_MCP_PANEL") {
                self.panel_open = !v.is_empty() && v != "0";
                self.tab = match v.as_str() {
                    "permissions" => ui::Tab::Permissions,
                    "connect" => ui::Tab::Connect,
                    "activity" => ui::Tab::Activity,
                    _ => ui::Tab::Settings,
                };
            }
            if let Ok(t) = std::env::var("RUSTUDIO_MCP_TOKEN") {
                if !t.is_empty() {
                    self.settings.token = t;
                }
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = keep;
            self.settings = McpSettings::load(None);
            let _ = self.settings.save_web();
            // Support `?mcp=1` or `?mcp_panel=1` URL query params for local testing.
            if let Some(search) = web_sys::window().and_then(|w| w.location().search().ok()) {
                for pair in search.trim_start_matches('?').split('&') {
                    if pair == "mcp=1" || pair == "mcp=true" {
                        self.settings.enabled = true;
                    } else if let Some(p) = pair.strip_prefix("mcp_panel=") {
                        self.panel_open = !p.is_empty() && p != "0";
                        self.tab = match p {
                            "permissions" => ui::Tab::Permissions,
                            "connect" => ui::Tab::Connect,
                            "activity" => ui::Tab::Activity,
                            _ => ui::Tab::Settings,
                        };
                    } else if let Some(tok) = pair.strip_prefix("mcp_token=") {
                        if !tok.is_empty() {
                            self.settings.token = tok.to_string();
                        }
                    } else if let Some(sid) = pair.strip_prefix("mcp_session=") {
                        if sid.len() >= 8 {
                            self.settings.session_id = sid.to_string();
                        }
                    }
                }
            }
        }
    }

    /// The bridge's own run (`--mcp-child`): the person's permissions, no
    /// server and no entry among the windows.
    #[cfg(not(target_arch = "wasm32"))]
    fn serve_bridge(&mut self) {
        self.started = true;
        self.settings = McpSettings::load(settings::path().as_deref());
        self.child = Some(child::Calls::listen());
    }

    pub fn wanted(&self) -> bool {
        self.settings.enabled || self.env_port.is_some()
    }

    /// True when MCP has an active transport or pending work that should keep
    /// being serviced while the window is hidden or Android is suspended.
    pub fn is_background_active(&self) -> bool {
        if self.wanted() || !self.pending.is_empty() || !self.confirm.is_empty() {
            return true;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if self.server.is_some() {
            return true;
        }
        #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
        if self.web.is_some() || !self.auth_requests.is_empty() {
            return true;
        }
        false
    }

    /// True when MCP has incoming jobs or in-flight ops that should be ticked
    /// immediately rather than waiting for the idle background poll cadence.
    pub fn has_urgent_work(&self) -> bool {
        if !self.pending.is_empty() {
            return true;
        }
        #[cfg(any(target_os = "ios", target_os = "android"))]
        if self.web.as_ref().is_some_and(|w| w.has_pending_work()) {
            return true;
        }
        false
    }

    /// Saves the settings (when this run keeps them).
    pub fn save_settings(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(f) = &self.settings_file {
            if let Err(e) = self.settings.save(f) {
                self.error = Some(format!("Could not save the MCP settings: {e}"));
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = self.settings.save_web();
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn port(&self) -> Option<u16> {
        self.server.as_ref().map(|s| s.port)
    }

    #[cfg(target_arch = "wasm32")]
    pub fn port(&self) -> Option<u16> {
        None
    }

    /// The tool calls waiting for the UI thread.
    #[cfg(not(target_arch = "wasm32"))]
    fn calls(&self) -> Option<&Receiver<Job>> {
        self.child.as_ref().map(|c| &c.jobs).or(self.server.as_ref().map(|s| &s.jobs))
    }

    /// Local loopback Streamable HTTP URL (`http://127.0.0.1:<port>/mcp`),
    /// available on desktop, Android, and iOS (for Termux, local Android AI
    /// clients, or PC via `adb forward`).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn local_url(&self) -> String {
        let p = self.port().unwrap_or(self.env_port.unwrap_or(self.settings.port));
        format!("http://127.0.0.1:{p}/mcp")
    }

    pub fn url(&self) -> Option<String> {
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        {
            self.port().map(|p| format!("http://127.0.0.1:{p}/mcp"))
        }
        #[cfg(target_arch = "wasm32")]
        {
            self.web
                .as_ref()
                .and_then(|w| w.mcp_url())
                .or_else(|| Some(web_transport::fallback_mcp_url(&self.settings.session_id)))
        }
        #[cfg(any(target_os = "ios", target_os = "android"))]
        {
            self.web
                .as_ref()
                .and_then(|w| w.mcp_url())
                .or_else(|| Some(web_transport::fallback_mcp_url_for(&self.settings.session_id, &self.settings.relay_url)))
        }
    }

    pub fn clients(&self) -> Vec<server::ClientInfo> {
        let mut out = Vec::new();
        #[cfg(not(target_arch = "wasm32"))]
        if let Ok(s) = self.shared.lock() {
            out.extend(s.connected());
        }
        #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
        if let Some(w) = &self.web {
            out.extend(w.clients());
        }
        out
    }

    /// Reconnects the mobile cloud relay immediately after returning from background.
    pub fn on_resumed(&self) {
        #[cfg(any(target_os = "ios", target_os = "android"))]
        if let Some(w) = &self.web {
            w.on_resumed();
        }
    }

    fn deliver_reply(&self, reply: ReplySink, r: ToolResult) {
        match reply {
            #[cfg(not(target_arch = "wasm32"))]
            ReplySink::Channel(tx) => {
                let _ = tx.send(r);
            }
            #[cfg(not(target_arch = "wasm32"))]
            ReplySink::Bridge => child::answer(&r),
            ReplySink::Web { req_id, rpc_id } => {
                #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
                if let Some(w) = &self.web {
                    w.send_tool_result(&req_id, &rpc_id, &r);
                }
                #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
                let _ = (req_id, rpc_id, r);
            }
        }
    }

    /// Starts or stops the local `127.0.0.1` HTTP server to match the settings.
    #[cfg(not(target_arch = "wasm32"))]
    fn sync_server(&mut self, ctx: &egui::Context) {
        if self.child.is_some() {
            return;
        }
        let want = self.wanted();
        let port = self.env_port.unwrap_or(self.settings.port);
        {
            let mut s = self.shared.lock().unwrap();
            s.token = self.settings.token.clone();
            s.require_token = self.settings.require_token;
            s.ctx = Some(ctx.clone());
        }
        // A port change restarts it.
        if self.server.as_ref().is_some_and(|s| !(port..port.saturating_add(settings::PORT_TRIES)).contains(&s.port)) {
            self.server = None;
            self.shared.lock().unwrap().clients.clear();
        }
        if want && self.server.is_none() && self.error.is_none() {
            match Server::start(port, settings::PORT_TRIES, self.shared.clone()) {
                Ok(s) => {
                    #[cfg(not(any(target_os = "ios", target_os = "android")))]
                    {
                        self.error = None;
                    }
                    self.server = Some(s);
                }
                Err(e) => {
                    #[cfg(any(target_os = "ios", target_os = "android"))]
                    log::warn!(target: "rustudio::mcp", "local 127.0.0.1 MCP bind failed: {e}");
                    #[cfg(not(any(target_os = "ios", target_os = "android")))]
                    {
                        self.error = Some(e);
                    }
                }
            }
        } else if !want && self.server.is_some() {
            self.stop_server();
        }
        if !want {
            self.error = None;
        }
    }

    #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
    fn sync_server_web(&mut self, ctx: &egui::Context, info: &J) {
        let want = self.wanted();
        #[cfg(any(target_os = "ios", target_os = "android"))]
        let desired_ws_url = web_transport::derive_relay_ws_url(&self.settings.relay_url);
        #[cfg(any(target_os = "ios", target_os = "android"))]
        if self
            .web
            .as_ref()
            .is_some_and(|w| w.session_id() != self.settings.session_id || w.ws_url() != desired_ws_url)
        {
            self.stop_server();
        }
        #[cfg(target_arch = "wasm32")]
        if self
            .web
            .as_ref()
            .is_some_and(|w| w.session_id() != self.settings.session_id)
        {
            self.stop_server();
        }
        if want && self.web.is_none() && self.error.is_none() {
            #[cfg(target_arch = "wasm32")]
            {
                self.web = Some(web_transport::WebTransport::start(
                    self.settings.session_id.clone(),
                    self.settings.token.clone(),
                    self.settings.require_token,
                    info.clone(),
                    ctx.clone(),
                ));
            }
            #[cfg(any(target_os = "ios", target_os = "android"))]
            {
                self.web = Some(web_transport::WebTransport::start_with_override(
                    &self.settings.relay_url,
                    self.settings.session_id.clone(),
                    self.settings.token.clone(),
                    self.settings.require_token,
                    info.clone(),
                    ctx.clone(),
                ));
            }
        } else if !want && self.web.is_some() {
            self.stop_server();
        }
        if let Some(w) = &mut self.web {
            w.sync_settings(&self.settings.token, self.settings.require_token, info, ctx);
            w.tick(ctx);
            if let web_transport::WebState::Error(e) = w.state() {
                self.error = Some(e);
            } else {
                self.error = None;
            }
        }
        if !want {
            self.error = None;
        }
    }

    fn stop_server(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.server = None;
            self.shared.lock().unwrap().clients.clear();
        }
        // Calls still queued or running get an answer.
        let pending = std::mem::take(&mut self.pending);
        for p in pending {
            self.deliver_reply(p.reply, ToolResult::error("rustudio's MCP server was turned off"));
        }
        let confirm = std::mem::take(&mut self.confirm);
        for (job, _, _) in confirm {
            self.deliver_reply(job.reply, ToolResult::error("rustudio's MCP server was turned off"));
        }
        #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
        {
            self.auth_requests.clear();
            self.web = None;
        }
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        {
            if let Some(f) = self.session_file.take() {
                let _ = std::fs::remove_file(f);
            }
            self.session_json.clear();
        }
    }

    /// Retries listening after an error (the panel's button, a port change).
    pub fn retry(&mut self) {
        self.error = None;
        self.stop_server();
    }

    fn log_start(&mut self, job: &Job) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        let mut args = job.args.to_string();
        clip_text(&mut args, 300);
        self.activity.push_front(Activity {
            id,
            at: chrono::Local::now().format("%H:%M:%S").to_string(),
            client: job.client.clone(),
            tool: job.tool.clone(),
            args,
            ok: None,
            result: String::new(),
            started: Instant::now(),
            ms: None,
        });
        self.activity.truncate(ACTIVITY);
        id
    }

    pub(crate) fn log_end(&mut self, id: u64, r: &ToolResult) {
        if let Some(a) = self.activity.iter_mut().find(|a| a.id == id) {
            a.ok = Some(!r.is_error);
            let mut s = r.summary();
            clip_text(&mut s, 2000);
            a.result = s;
            a.ms = Some(a.started.elapsed().as_millis());
        }
    }

    pub(crate) fn next_eval_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    /// Calls still running or waiting for the person to allow them.
    pub(crate) fn has_work(&self) -> bool {
        !self.pending.is_empty() || !self.confirm.is_empty()
    }
}

/// What a tool does now: answered, or an operation to poll.
pub(crate) enum Step {
    Done(ToolResult),
    Wait(Op, Duration),
}

impl From<ToolResult> for Step {
    fn from(r: ToolResult) -> Self {
        Step::Done(r)
    }
}

impl crate::app::Editor {
    /// The MCP server's frame: settings, listening, calls, pending work.
    pub fn mcp_tick(&mut self, ctx: &egui::Context) {
        #[cfg(not(target_arch = "wasm32"))]
        if self.harness.mcp_child && self.mcp.child.is_none() {
            self.mcp.serve_bridge();
        }
        let keep = crate::layout_store::enabled(&self.harness);
        self.mcp.init(keep);
        #[cfg(not(target_arch = "wasm32"))]
        self.mcp.sync_server(ctx);
        #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
        {
            let info = self.mcp_session_json(0);
            self.mcp.sync_server_web(ctx, &info);
        }
        self.mcp.output.sync(&self.game.log, self.game.log_drained);
        let rev = (self.game.doc.id, self.game.doc.revision);
        if (self.mcp.doc_rev.0, self.mcp.doc_rev.1) != rev {
            self.mcp.doc_rev = (rev.0, rev.1, Instant::now());
        }
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        self.mcp_publish_session();
        #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
        {
            if let Some(w) = &mut self.mcp.web {
                for a in w.drain_auth_requests() {
                    if self.mcp.auth_requests.iter().any(|existing| existing.auth_id == a.auth_id) {
                        continue;
                    }
                    while self.mcp.auth_requests.len() >= MAX_AUTH_REQUESTS {
                        self.mcp.auth_requests.pop_front();
                    }
                    self.mcp.auth_requests.push_back(a);
                }
            }
            while self
                .mcp
                .auth_requests
                .front()
                .is_some_and(|a| a.asked.elapsed() > CONFIRM_TIMEOUT)
            {
                if let Some(a) = self.mcp.auth_requests.pop_front() {
                    if let Some(w) = &self.mcp.web {
                        w.send_auth_decision(&a.auth_id, false);
                    }
                }
            }
        }
        let mut any_transport = false;
        #[cfg(not(target_arch = "wasm32"))]
        {
            any_transport |= self.mcp.calls().is_some();
        }
        #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
        {
            any_transport |= self.mcp.web.is_some();
        }
        if !any_transport {
            return;
        }
        let mut jobs: Vec<Job> = Vec::new();
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(calls) = self.mcp.calls() {
            jobs.extend(calls.try_iter());
        }
        #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
        if let Some(w) = &mut self.mcp.web {
            jobs.extend(w.drain_jobs());
        }
        for job in jobs {
            self.mcp_take(ctx, job);
        }
        // Calls the person didn't answer in time.
        while self.mcp.confirm.front().is_some_and(|(_, _, at)| at.elapsed() > CONFIRM_TIMEOUT) {
            let (job, act, _) = self.mcp.confirm.pop_front().unwrap();
            self.mcp_finish(job.reply, act, ToolResult::error("Nobody allowed this call in rustudio within 2 minutes (the MCP panel asks the person to allow writes)."));
        }
        let pending = std::mem::take(&mut self.mcp.pending);
        for mut p in pending {
            match self.mcp_poll(&mut p.op, ctx) {
                Some(r) => self.mcp_finish(p.reply, p.act, r),
                None if Instant::now() > p.deadline => {
                    let r = self.mcp_timeout(&p.op);
                    self.mcp_finish(p.reply, p.act, r);
                }
                None => self.mcp.pending.push(p),
            }
        }
        if !self.mcp.pending.is_empty() {
            ctx.request_repaint_after(Duration::from_millis(16));
        } else if !self.mcp.confirm.is_empty() {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
        #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
        if !self.mcp.auth_requests.is_empty() {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
    }

    /// A call that came in.
    fn mcp_take(&mut self, ctx: &egui::Context, job: Job) {
        let act = self.mcp.log_start(&job);
        match self.mcp_gate(&job) {
            Err(e) => self.mcp_finish(job.reply, act, ToolResult::error(e)),
            Ok(true) => {
                ctx.request_repaint();
                self.mcp.confirm.push_back((job, act, Instant::now()));
            }
            Ok(false) => self.mcp_run(ctx, job, act),
        }
    }

    /// Whether this run's time only goes on for a call: simulated time that
    /// MCP drives, with no schedule or end of the run's own.
    #[cfg(not(target_arch = "wasm32"))]
    fn mcp_steps_time(&self) -> bool {
        let run = &self.harness.run;
        rustudio_core::sim_clock::on()
            && self.mcp.calls().is_some()
            && !run.start_play
            && !run.finished
            && run.end_after.is_none()
            && run.screenshot.is_none()
            && run.bench.is_none()
            && run.profile.is_none()
            && self.harness.record.is_none()
    }

    /// Before each frame of a run without a window (offscreen.rs). With no
    /// call to work on, a run that MCP drives waits here for the next one, so
    /// no game time passes. False when there won't be one: the bridge is gone.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn mcp_hold(&mut self, ctx: &egui::Context) -> bool {
        use std::sync::mpsc::RecvTimeoutError;
        self.set_still(false);
        if self.mcp.child.as_ref().is_some_and(|c| c.bridge_gone()) {
            return false;
        }
        if !self.mcp_steps_time() {
            return true;
        }
        while !self.mcp.has_work() {
            let Some(calls) = self.mcp.calls() else { return true };
            match calls.recv_timeout(Duration::from_millis(250)) {
                // (the tick: what can be answered without a frame is)
                Ok(job) => {
                    self.mcp_take(ctx, job);
                    self.mcp_tick(ctx);
                }
                // (the server's settings and session file are kept up here)
                Err(RecvTimeoutError::Timeout) => self.mcp_tick(ctx),
                Err(RecvTimeoutError::Disconnected) => return self.mcp.child.is_none(),
            }
        }
        self.set_still(!self.mcp.pending.iter().any(|p| p.op.needs_time()));
        true
    }

    /// Whether anyone will see the next frame of a run in simulated time: a
    /// picture is taken of it, or is due so soon after that it is drawn to
    /// have the view ready.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn next_frame_seen(&self) -> bool {
        const STEPS: f64 = 3.5;
        let run = &self.harness.run;
        let (Some(dt), Some(now)) = (rustudio_core::sim_clock::dt_f64(), run.seconds()) else { return true };
        if self.still || !self.game.is_playing() || run.bench.is_some() || run.profile.is_some() || self.harness.selftest.is_some() {
            return true;
        }
        let Ok(shot) = run.next_picture() else { return true };
        let film = self.harness.record.as_ref().map(|r| r.next_picture());
        let calls = self.mcp.pending.iter().filter_map(|p| p.op.next_picture());
        calls.chain(shot).chain(film).any(|at| at <= now + STEPS * dt)
    }

    /// A still frame draws the game as it is: no clock moves and Play doesn't
    /// step.
    #[cfg(not(target_arch = "wasm32"))]
    fn set_still(&mut self, still: bool) {
        self.still = still;
        if let Some(dt) = rustudio_core::sim_clock::dt() {
            self.game.fixed_dt = Some(if still { 0.0 } else { dt });
        }
    }

    pub(crate) fn mcp_finish(&mut self, reply: ReplySink, act: u64, r: ToolResult) {
        self.mcp.log_end(act, &r);
        self.mcp.deliver_reply(reply, r);
    }

    /// A tool call of a program: an MCP client or the assistant.
    pub(crate) fn agent_call(&mut self, ctx: &egui::Context, tool: &str, args: &J) -> Step {
        // From here on the program's code, not the person, may be behind what
        // the place does.
        if matches!(tool, "run_luau" | "load_plugin" | "reload_plugin" | "ui_action" | "play" | "send_input" | "advance") {
            rustudio_core::speech::agent_ran();
        }
        self.mcp_call(ctx, tool, args)
    }

    /// Runs a call (allowed, confirmed).
    pub(crate) fn mcp_run(&mut self, ctx: &egui::Context, job: Job, act: u64) {
        let step = self.agent_call(ctx, &job.tool, &job.args);
        match step {
            Step::Done(r) => self.mcp_finish(job.reply, act, r),
            Step::Wait(op, limit) => self.mcp.pending.push(Pending { reply: job.reply, act, op, deadline: Instant::now() + limit }),
        }
    }

    /// The person answered a confirmation.
    pub fn mcp_answer(&mut self, ctx: &egui::Context, act: u64, allow: bool) {
        let Some(i) = self.mcp.confirm.iter().position(|(_, a, _)| *a == act) else { return };
        let (job, act, _) = self.mcp.confirm.remove(i).unwrap();
        if allow {
            self.mcp_run(ctx, job, act);
        } else {
            self.mcp_finish(job.reply, act, ToolResult::error("The person in rustudio declined this call."));
        }
    }

    fn mcp_is_live(&self) -> bool {
        self.live_team_create_ids().is_some() || self.mcp_live_activity().is_some_and(|l| l.joined) || self.mcp_live_aside()
    }

    /// Whether a call may run: Err(why not), Ok(needs the person's OK).
    fn mcp_gate(&self, job: &Job) -> Result<bool, String> {
        let def = tools::find(&job.tool).ok_or_else(|| format!("Unknown tool {}", job.tool))?;
        let s = &self.mcp.settings;
        let off = |g: Group| format!("The \"{}\" tool group is off in this rustudio window (top bar > MCP > Allowed tools).", g.label());
        if !s.groups.allows(def.group) {
            return Err(off(def.group));
        }
        let live = self.mcp_is_live();
        let target = job.args.get("target").and_then(|t| t.as_str()).unwrap_or("edit");
        // Luau on a Play side is Play's; in the edit DataModel it is an edit.
        let luau_play = def.name == "run_luau" && target != "edit";
        if luau_play && !s.groups.play {
            return Err(off(Group::Play));
        }
        let live_write = live && (def.doc_write || (def.name == "run_luau" && !luau_play) || def.name == "apply_project" || def.name == "ui_action" || def.name == "load_plugin" || def.name == "reload_plugin");
        if live_write && !s.groups.live {
            return Err(format!(
                "The open place is a live Team Create session: this call could change it for every collaborator, and \"{}\" is off (top bar > MCP > Allowed tools).",
                Group::Live.label()
            ));
        }
        let dry = def.name == "apply_project" && job.args.get("dry_run").and_then(|d| d.as_bool()).unwrap_or(true);
        let writes = def.write && !dry;
        let ask = !self.mcp.allow_all
            && match s.confirm {
                Confirm::Never => false,
                Confirm::Live => writes && (live_write || def.group == Group::Live),
                Confirm::Writes => writes,
            };
        Ok(ask)
    }

    /// Keeps this window's entry in the sessions folder current.
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    fn mcp_publish_session(&mut self) {
        let Some(port) = self.mcp.port() else { return };
        if self.mcp.session_t.is_some_and(|t| t.elapsed() < Duration::from_secs(1)) {
            return;
        }
        self.mcp.session_t = Some(Instant::now());
        let info = self.mcp_session_json(port);
        if let Ok(mut s) = self.mcp.shared.lock() {
            s.info = info.clone();
        }
        let text = info.to_string();
        if text == self.mcp.session_json && self.mcp.session_file.as_ref().is_some_and(|f| f.exists()) {
            return;
        }
        if let Some(dir) = sessions::dir() {
            let file = dir.join(format!("{}.json", std::process::id()));
            if std::fs::create_dir_all(&dir).is_ok() && std::fs::write(&file, &text).is_ok() {
                self.mcp.session_file = Some(file);
                self.mcp.session_json = text;
            }
        }
    }

    pub(crate) fn mcp_mode(&self) -> &'static str {
        use rustudio_engine::runtime::RunMode;
        match self.game.play.as_ref().map(|p| p.mode) {
            None => "edit",
            Some(RunMode::Run) => "run",
            Some(_) => "play",
        }
    }

    fn mcp_session_json(&self, port: u16) -> J {
        let doc = &self.game.doc;
        let live = self.live_team_create_ids();
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        let url = format!("http://127.0.0.1:{port}/mcp");
        #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
        let url = {
            let _ = port;
            self.mcp.url().unwrap_or_default()
        };
        #[cfg(not(target_arch = "wasm32"))]
        let pid = std::process::id();
        #[cfg(target_arch = "wasm32")]
        let pid = 0u32;
        json!({
            "pid": pid,
            "port": port,
            "url": url,
            "title": doc.title,
            "file": doc.path.as_ref().map(|p| p.display().to_string()),
            "place_id": doc.cloud.as_ref().map(|o| o.place_id),
            "universe_id": doc.cloud.as_ref().map(|o| o.universe_id),
            "live": live.is_some(),
            "mode": self.mcp_mode(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(at: &str, text: &str) -> LogLine {
        LogLine { at: at.into(), level: Level::Info, text: text.into() }
    }

    #[test]
    fn clip_text_keeps_char_boundaries() {
        // Thai is three bytes: 2000 falls inside the 667th character.
        let mut thai = "ก".repeat(1000);
        clip_text(&mut thai, 2000);
        assert_eq!(thai.chars().count(), 667);
        assert!(thai.ends_with('…'));

        // Emoji are four bytes: 401 falls inside the 101st.
        let mut emoji = "😀".repeat(101);
        clip_text(&mut emoji, 401);
        assert_eq!(emoji.chars().count(), 101);
        assert!(emoji.ends_with('…'));

        // Fits: untouched, no ellipsis.
        let mut short = "สวัสดี".to_string();
        clip_text(&mut short, 300);
        assert_eq!(short, "สวัสดี");
    }

    #[test]
    fn output_mirror_follows_appends_trims_and_clears() {
        let mut m = OutputMirror::default();
        let mut log = vec![line("1", "a"), line("2", "b")];
        m.sync(&log, 0);
        assert_eq!(m.next, 2);
        log.push(line("3", "c"));
        m.sync(&log, 0);
        assert_eq!(m.since(2).map(|l| l.text.as_str()).collect::<Vec<_>>(), ["c"]);
        // The panel trims its oldest lines: nothing is taken twice.
        log.drain(0..2);
        log.push(line("4", "d"));
        m.sync(&log, 2);
        assert_eq!(m.next, 4);
        // Cleared, then new lines.
        log.clear();
        log.push(line("5", "e"));
        m.sync(&log, 2);
        assert_eq!(m.since(4).map(|l| l.text.as_str()).collect::<Vec<_>>(), ["e"]);
        // Cleared and refilled to the same length: still seen as new.
        log.clear();
        log.push(line("6", "f"));
        m.sync(&log, 2);
        assert_eq!(m.since(5).map(|l| l.text.as_str()).collect::<Vec<_>>(), ["f"]);
        // Nothing new: nothing added.
        m.sync(&log, 2);
        assert_eq!(m.next, 6);
    }

    #[test]
    fn ui_action_dispatches_menu_and_publish_actions() {
        let ctx = egui::Context::default();
        let mut app = crate::app::RustudioApp::new_in(
            &ctx, None, None, None, crate::app::Harness::test_empty(), false,
        );
        let ed = &mut app.ed;

        let before = ed.show_wireframe;
        let Step::Done(res) = ed.mcp_call(&ctx, "ui_action", &serde_json::json!({ "action": "wireframe" })) else {
            panic!("expected synchronous ui_action");
        };
        assert!(!res.is_error, "{res:?}");
        assert_eq!(ed.show_wireframe, !before);

        assert!(ed.cloud_upload_mode().is_none());
        let Step::Done(res) = ed.mcp_call(&ctx, "ui_action", &serde_json::json!({ "action": "publish" })) else {
            panic!("expected synchronous ui_action");
        };
        assert!(!res.is_error, "{res:?}");
        assert_eq!(ed.cloud_upload_mode(), Some(rustudio_account::VersionType::Published));

        let Step::Done(res) = ed.mcp_call(&ctx, "ui_action", &serde_json::json!({ "action": "not_a_real_action" })) else {
            panic!("expected synchronous ui_action");
        };
        assert!(res.is_error);
    }

    #[test]
    fn stop_ends_a_play_that_is_still_starting() {
        let ctx = egui::Context::default();
        let mut app = crate::app::RustudioApp::new_in(&ctx, None, None, None, crate::app::Harness::test_empty(), false);
        let ed = &mut app.ed;
        ed.game.start_play_threaded_async(rustudio_engine::runtime::RunMode::Run, &mut (), false, None);
        assert!(ed.game.is_play_starting() && !ed.game.is_playing());
        let (tx, rx) = std::sync::mpsc::channel();
        ed.mcp.pending.push(Pending {
            reply: ReplySink::Channel(tx),
            act: 0,
            op: Op::Play { want: true, out_from: 0 },
            deadline: Instant::now() + Duration::from_secs(60),
        });
        let Step::Done(res) = ed.mcp_call(&ctx, "stop", &json!({})) else { panic!("expected an answer") };
        assert!(!res.is_error && !res.summary().contains("Not playing"), "{res:?}");
        assert!(!ed.game.is_play_starting(), "Play would run after stop had answered");
        assert!(rx.try_recv().unwrap().is_error, "the play call waiting for it is answered");
        assert!(ed.mcp.pending.is_empty());
    }

    /// A hidden window with "pause in the background" steps nothing, so the
    /// close never finishes on its own.
    #[test]
    fn stop_ends_play_when_nothing_steps_the_session() {
        let ctx = egui::Context::default();
        let mut app = crate::app::RustudioApp::new_in(&ctx, None, None, None, crate::app::Harness::test_empty(), false);
        let ed = &mut app.ed;
        let sss = ed.game.doc.find_child(ed.game.doc.dom.root_ref(), "ServerScriptService").unwrap();
        ed.game.doc.insert(
            sss,
            rbx_dom_weak::InstanceBuilder::new("Script").with_property("Source", "game:BindToClose(function() task.wait(1000) end)".to_string()),
        );
        ed.start_play(rustudio_engine::runtime::RunMode::Run);
        assert!(ed.game.is_playing());
        for _ in 0..30 {
            ed.play_tick(&ctx, 1.0 / 60.0);
        }
        let Step::Wait(mut op, limit) = ed.mcp_call(&ctx, "stop", &json!({})) else { panic!("BindToClose holds the close") };
        assert!(limit < Duration::from_secs(60), "clients give up on a call after a minute");
        assert!(ed.mcp_poll(&mut op, &ctx).is_none());
        let res = ed.mcp_timeout(&op);
        assert!(!res.is_error, "{res:?}");
        assert!(!ed.game.is_playing(), "Play is over");
    }

    fn app(ctx: &egui::Context) -> crate::app::RustudioApp {
        crate::app::RustudioApp::new_in(ctx, None, None, None, crate::app::Harness::test_empty(), false)
    }

    /// A call's answer, frames running until it is there.
    fn call(ed: &mut crate::app::Editor, ctx: &egui::Context, tool: &str, args: J) -> Result<J, String> {
        let r = match ed.mcp_call(ctx, tool, &args) {
            Step::Done(r) => r,
            Step::Wait(mut op, _) => {
                let end = Instant::now() + Duration::from_secs(30);
                loop {
                    if let Some(r) = ed.mcp_poll(&mut op, ctx) {
                        break r;
                    }
                    assert!(Instant::now() < end, "{tool} never answered");
                    ed.play_tick(ctx, 1.0 / 60.0);
                    ed.plugin_tick(1.0 / 60.0);
                }
            }
        };
        let text = r.content[0]["text"].as_str().unwrap().to_string();
        if r.is_error { Err(text) } else { Ok(serde_json::from_str(&text).unwrap_or(J::String(text))) }
    }

    fn part(ed: &mut crate::app::Editor, name: &str) -> rbx_dom_weak::types::Ref {
        let ws = ed.game.doc.workspace().unwrap();
        ed.game.doc.insert(ws, rbx_dom_weak::InstanceBuilder::new("Part").with_name(name))
    }

    #[test]
    fn get_properties_reads_what_nothing_stores() {
        let ctx = egui::Context::default();
        let mut app = app(&ctx);
        let ed = &mut app.ed;
        part(ed, "P");
        call(ed, &ctx, "run_luau", json!({ "code": "workspace.P.Position = Vector3.new(1, 2.5, -3) workspace.P.Orientation = Vector3.new(0, 90, 0)" })).unwrap();
        let read = call(ed, &ctx, "get_properties", json!({ "path": "Workspace.P", "properties": ["Position", "Orientation", "Parent"] })).unwrap();
        assert_eq!(read["properties"], json!({ "Position": [1, 2.5, -3], "Orientation": [0, 90, 0], "Parent": "Workspace" }));
        // Set by the tools, they move the part: Luau reads the same.
        call(ed, &ctx, "create_instance", json!({ "parent": "Workspace", "class": "Part", "name": "Q", "properties": { "Position": [4, 5, 6], "Orientation": [0, 90, 0] } })).unwrap();
        call(ed, &ctx, "set_properties", json!({ "path": "Workspace.Q", "properties": { "Position": [7, 8, 9] } })).unwrap();
        let read = call(ed, &ctx, "get_properties", json!({ "path": "Workspace.Q", "properties": ["Position", "Orientation"] })).unwrap();
        assert_eq!(read["properties"], json!({ "Position": [7, 8, 9], "Orientation": [0, 90, 0] }));
        let luau = "local q = workspace.Q return q.Position == Vector3.new(7, 8, 9), q.CFrame.LookVector:FuzzyEq(Vector3.new(-1, 0, 0))";
        assert_eq!(call(ed, &ctx, "run_luau", json!({ "code": luau })).unwrap()["returned"], json!([true, true]));
        let ids = json!({ "path": "game", "properties": ["PlaceId", "GameId", "CreatorId"] });
        let read = call(ed, &ctx, "get_properties", ids.clone()).unwrap();
        assert_eq!(read["properties"], json!({ "PlaceId": 0, "GameId": 0, "CreatorId": 0 }));
        ed.game.doc.set_cloud(rustudio_account::CloudOrigin { place_id: 11, universe_id: 22, creator_id: 33, ..Default::default() });
        let read = call(ed, &ctx, "get_properties", ids).unwrap();
        assert_eq!(read["properties"], json!({ "PlaceId": 11, "GameId": 22, "CreatorId": 33 }));
    }

    #[test]
    fn trail_lifetime_keeps_studios_limits_from_luau_and_tools() {
        let ctx = egui::Context::default();
        let mut app = app(&ctx);
        let ed = &mut app.ed;
        let luau = "local t = Instance.new('Trail', workspace) local out = {} \
            for _, v in {0, -1, 0.5, 21, math.huge} do t.Lifetime = v table.insert(out, math.round(t.Lifetime * 1000)) end \
            t.Lifetime = 0/0 table.insert(out, tostring(t.Lifetime)) return table.unpack(out)";
        assert_eq!(call(ed, &ctx, "run_luau", json!({ "code": luau })).unwrap()["returned"], json!([10, 10, 500, 20000, 20000, "nan"]));
        let life = |ed: &mut crate::app::Editor| {
            call(ed, &ctx, "get_properties", json!({ "path": "Workspace.T", "properties": ["Lifetime"] })).unwrap()["properties"]["Lifetime"].as_f64().unwrap()
        };
        call(ed, &ctx, "create_instance", json!({ "parent": "Workspace", "class": "Trail", "name": "T", "properties": { "Lifetime": 50 } })).unwrap();
        assert_eq!(life(ed), 20.0);
        call(ed, &ctx, "set_properties", json!({ "path": "Workspace.T", "properties": { "Lifetime": -3 } })).unwrap();
        assert!((life(ed) - 0.01).abs() < 1e-6);
    }

    #[test]
    fn beam_and_emitter_keep_studios_limits_from_luau_and_tools() {
        let ctx = egui::Context::default();
        let mut app = app(&ctx);
        let ed = &mut app.ed;
        let luau = "local b = Instance.new('Beam') local out = {} \
            for _, v in {0, 1.7, 1001, 1e10, math.huge, 0/0} do b.Segments = 10 b.Segments = v table.insert(out, b.Segments) end \
            for _, k in {'Width0', 'Width1'} do for _, v in {-1, 0/0, 3} do b[k] = v table.insert(out, b[k]) end end \
            local e = Instance.new('ParticleEmitter') e.TimeScale = 5 e.Brightness = 1e6 e.Rate = -1 \
            table.insert(out, e.TimeScale) table.insert(out, e.Brightness) table.insert(out, e.Rate) return table.unpack(out)";
        assert_eq!(
            call(ed, &ctx, "run_luau", json!({ "code": luau })).unwrap()["returned"],
            json!([1, 1, 1000, 1, 1, 1, 0, 0, 3, 0, 0, 3, 1, 10000, -1])
        );
        call(ed, &ctx, "create_instance", json!({ "parent": "Workspace", "class": "Beam", "name": "B", "properties": { "Segments": 5000, "Width1": -2 } })).unwrap();
        let read = call(ed, &ctx, "get_properties", json!({ "path": "Workspace.B", "properties": ["Segments", "Width1"] })).unwrap();
        assert_eq!(read["properties"], json!({ "Segments": 1000, "Width1": 0 }));
    }

    #[test]
    fn a_fidelity_set_from_luau_is_saved_and_undone_whole() {
        let ctx = egui::Context::default();
        let mut app = app(&ctx);
        let ed = &mut app.ed;
        let make = "local a, b = Instance.new('Part'), Instance.new('Part')
            a.Size, b.Size = Vector3.new(8, 2, 4), Vector3.new(2, 8, 4)
            a.Position, b.Position = Vector3.new(0, 1, 0), Vector3.new(-3, 4, 0)
            a.Parent, b.Parent = workspace, workspace
            local u = a:UnionAsync({ b })
            u.Name = 'U' u.Parent = workspace";
        call(ed, &ctx, "run_luau", json!({ "code": make })).unwrap();
        ed.settle_collision_data(true);
        let read = "return workspace.U.CollisionFidelity.Name, workspace.U.FluidFidelity.Name";
        let set = "workspace.U.CollisionFidelity = Enum.CollisionFidelity.Hull workspace.U.FluidFidelity = Enum.FluidFidelity.UseCollisionGeometry";
        call(ed, &ctx, "run_luau", json!({ "code": set })).unwrap();
        ed.settle_collision_data(true);
        assert_eq!(call(ed, &ctx, "run_luau", json!({ "code": read })).unwrap()["returned"], json!(["Hull", "UseCollisionGeometry"]));
        for xml in [false, true] {
            let saved = rustudio_core::doc::Document::from_place_bytes(&ed.game.doc.encode_all(xml).unwrap(), "saved".into()).unwrap();
            let u = saved.find_named(saved.workspace().unwrap(), "U").unwrap();
            let one = Some(rbx_dom_weak::types::Variant::Enum(rbx_dom_weak::types::Enum::from_u32(1)));
            assert_eq!((saved.prop(u, "CollisionFidelity"), saved.prop(u, "FluidFidelity")), (one.clone(), one), "xml: {xml}");
        }
        ed.game.doc.undo();
        ed.settle_collision_data(true);
        assert_eq!(call(ed, &ctx, "run_luau", json!({ "code": read })).unwrap()["returned"], json!(["Default", "Automatic"]));
    }

    /// A script's UsePreciseGeometry is saved with its mesh, and its Box on a
    /// mesh that isn't centred goes around that mesh.
    #[test]
    fn a_script_sets_values_that_need_the_mesh() {
        use rbx_dom_weak::types::{ContentId, Enum, Variant};
        use rbx_dom_weak::InstanceBuilder;
        const MESH: &str = "rbxtemp://test-mcp-off-centre";
        rustudio_core::assets::register_generated(MESH, rustudio_physics::collision::l_prism_obj().into_bytes());
        let ctx = egui::Context::default();
        let mut app = app(&ctx);
        let ed = &mut app.ed;
        ed.settle_collision_data(true);
        let ws = ed.game.doc.workspace().unwrap();
        let part = InstanceBuilder::new("MeshPart").with_name("M").with_property("MeshId", Variant::ContentId(ContentId::from(MESH)));
        ed.game.doc.insert(ws, part);
        // (Without data it reads as Box: setting Box then changes nothing.)
        let set = "workspace.M.CollisionFidelity = Enum.CollisionFidelity.Default workspace.M.CollisionFidelity = Enum.CollisionFidelity.Box
            workspace.M.FluidFidelity = Enum.FluidFidelity.UsePreciseGeometry";
        call(ed, &ctx, "run_luau", json!({ "code": set })).unwrap();
        ed.settle_collision_data(true);
        let read = "return workspace.M.CollisionFidelity.Name, workspace.M.FluidFidelity.Name";
        assert_eq!(call(ed, &ctx, "run_luau", json!({ "code": read })).unwrap()["returned"], json!(["Hull", "UsePreciseGeometry"]));
        for xml in [false, true] {
            let saved = rustudio_core::doc::Document::from_place_bytes(&ed.game.doc.encode_all(xml).unwrap(), "saved".into()).unwrap();
            let m = saved.find_named(saved.workspace().unwrap(), "M").unwrap();
            let of = |value| Some(Variant::Enum(Enum::from_u32(value)));
            assert_eq!((saved.prop(m, "CollisionFidelity"), saved.prop(m, "FluidFidelity")), (of(1), of(2)), "xml: {xml}");
            assert!(matches!(saved.prop(m, "AeroMeshData"), Some(Variant::SharedString(s)) if !s.data().is_empty()), "xml: {xml}");
        }

        // What copies a part's mesh copies its FluidFidelity with it.
        let copy = "local function part() local p = Instance.new('Part') p.Parent = workspace return p end
            local M = workspace.M
            local C, D, U, V = M:Clone(), Instance.new('MeshPart'), part():UnionAsync({}), part():UnionAsync({})
            C.Name, D.Name, U.Name, V.Name = 'C', 'D', 'U', 'V'
            C.Parent, D.Parent, U.Parent, V.Parent = workspace, workspace, workspace, workspace
            C.FluidFidelity, U.FluidFidelity = Enum.FluidFidelity.Automatic, Enum.FluidFidelity.UsePreciseGeometry
            D:ApplyMesh(M) M:ApplyMesh(C)
            V:SubstituteGeometry(U)";
        call(ed, &ctx, "run_luau", json!({ "code": copy })).unwrap();
        ed.settle_collision_data(true);
        for (name, precise) in [("M", false), ("C", false), ("D", true), ("U", true), ("V", true)] {
            let doc = &ed.game.doc;
            let r = doc.find_named(ws, name).unwrap();
            let mesh = matches!(doc.prop(r, "AeroMeshData"), Some(Variant::SharedString(s)) if !s.data().is_empty());
            let value = Some(Variant::Enum(Enum::from_u32(if precise { 2 } else { 0 })));
            assert_eq!((doc.prop(r, "FluidFidelity"), mesh), (value, precise), "{name}");
        }
    }

    #[test]
    fn luau_adds_one_undo_step_and_none_when_it_only_reads() {
        use rbx_dom_weak::types::Variant;
        let ctx = egui::Context::default();
        let mut app = app(&ctx);
        let ed = &mut app.ed;
        let p = part(ed, "P");
        // A plugin's change, waiting for the plugin's own waypoint.
        ed.plugins
            .with_edit_vm(&mut ed.game.doc, |rt| {
                rustudio_player::luau_eval::start(&rt.lua, "workspace.P.Transparency = 0.25", 1, rustudio_engine::runtime::security::PLUGIN_IDENT)
            })
            .unwrap()
            .unwrap();
        let steps = ed.game.doc.undo_len();
        for code in ["return workspace.P.Transparency", "task.wait() return #game:GetDescendants()"] {
            call(ed, &ctx, "run_luau", json!({ "code": code })).unwrap();
            assert_eq!(ed.game.doc.undo_len(), steps, "{code}");
        }
        // One step, also for what it does after a wait and after it returned.
        let code = "local p = workspace.P task.delay(0, function() p.Reflectance = 0.5 end) p.Anchored = true task.wait() p.Name = 'Q'";
        call(ed, &ctx, "run_luau", json!({ "code": code })).unwrap();
        assert_eq!(ed.game.doc.undo_len(), steps + 1);
        assert_eq!(ed.game.doc.prop(p, "Reflectance"), Some(Variant::Float32(0.5)));
        call(ed, &ctx, "undo", json!({})).unwrap();
        let doc = &ed.game.doc;
        assert_eq!(doc.dom.get_by_ref(p).unwrap().name, "P");
        assert_ne!(doc.prop(p, "Anchored"), Some(Variant::Bool(true)));
        assert_ne!(doc.prop(p, "Reflectance"), Some(Variant::Float32(0.5)));
    }

    /// With the group that uploads assets off, code runs without that right
    /// (`security::PROGRAM`). Else it is command code: what it changes is one
    /// undo step, also in the edit place during Play, and reading adds none.
    #[test]
    fn luau_that_may_not_upload_is_command_code_all_the_same() {
        let ctx = egui::Context::default();
        let mut app = app(&ctx);
        let ed = &mut app.ed;
        let p = part(ed, "P");
        // (nil is refused before anything is sent)
        let upload = "local AS = game:GetService('AssetService') local _, e = pcall(AS.CreatePlatformContentAsync, AS, nil, Enum.AssetType.Model) return e.Code";
        let bind = "return pcall(function() game:GetService('ContextActionService'):BindAction('A', print, false, Enum.KeyCode.A) end)";
        let mut bound = Vec::new();
        for (places, code) in [(true, "InvalidArgument"), (false, "NotAllowed")] {
            ed.mcp.settings.groups.places = places;
            for playing in [false, true] {
                if playing {
                    ed.start_play(rustudio_engine::runtime::RunMode::Run);
                    assert!(ed.game.is_playing());
                }
                let run = |ed: &mut crate::app::Editor, code: &str| {
                    call(ed, &ctx, "run_luau", json!({ "code": code, "target": "edit" })).unwrap()["returned"].clone()
                };
                let steps = ed.game.edit_doc().undo_len();
                assert_eq!(run(ed, upload), json!([code]), "places {places}, playing {playing}");
                run(ed, "task.wait() return workspace.P.Name, #game:GetDescendants()");
                bound.push(run(ed, bind));
                assert_eq!(ed.game.edit_doc().undo_len(), steps, "a step for reading: places {places}, playing {playing}");
                run(ed, "workspace.P.Name = 'Q' task.wait() workspace.Q:SetAttribute('A', 1) workspace.Q:AddTag('T')");
                assert_eq!(ed.game.edit_doc().undo_len(), steps + 1, "places {places}, playing {playing}");
                assert!(ed.game.edit_doc_mut().undo().is_some());
                assert_eq!(ed.game.edit_doc().dom.get_by_ref(p).unwrap().name, "P");
                if playing {
                    ed.stop_play();
                }
            }
        }
        assert!(bound.iter().all(|b| b == &bound[0]), "{bound:?}");
    }

    #[test]
    fn the_edit_place_can_be_changed_during_play() {
        let ctx = egui::Context::default();
        let mut app = app(&ctx);
        let ed = &mut app.ed;
        part(ed, "P");
        part(ed, "Gone");
        let sss = ed.game.doc.find_child(ed.game.doc.dom.root_ref(), "ServerStorage").unwrap();
        ed.game.doc.insert(sss, rbx_dom_weak::InstanceBuilder::new("ModuleScript").with_name("M").with_property("Source", "return 1".to_string()));
        let edit_id = ed.game.doc.id;
        let steps = ed.game.doc.undo_len();
        ed.start_play(rustudio_engine::runtime::RunMode::Run);
        assert!(ed.game.is_playing());

        // Unasked, nothing changes, neither the game nor the place.
        let half = json!({ "path": "Workspace.P", "properties": { "Transparency": 0.5 } });
        for (tool, args) in [("set_properties", half.clone()), ("undo", json!({})), ("run_luau", json!({ "code": "workspace.P.Transparency = 0.5" }))] {
            let refused = call(ed, &ctx, tool, args).unwrap_err();
            assert!(refused.contains("Play is running") && refused.contains("\"edit\""), "{tool}: {refused}");
        }
        assert!(call(ed, &ctx, "set_properties", json!({ "path": "Workspace.P", "target": "server" })).is_err());
        assert_eq!(ed.game.edit_doc().undo_len(), steps);

        let edit = |mut args: J| {
            args["target"] = json!("edit");
            args
        };
        call(ed, &ctx, "set_properties", edit(half)).unwrap();
        call(ed, &ctx, "create_instance", edit(json!({ "parent": "Workspace", "class": "Folder", "name": "New" }))).unwrap();
        call(ed, &ctx, "delete_instances", edit(json!({ "paths": ["Workspace.Gone"] }))).unwrap();
        call(ed, &ctx, "set_source", edit(json!({ "path": "ServerStorage.M", "source": "return 2" }))).unwrap();
        call(ed, &ctx, "run_luau", edit(json!({ "code": "task.wait() workspace.New.Name = 'Newer'" }))).unwrap();
        assert_eq!(ed.game.edit_doc().undo_len(), steps + 5);
        call(ed, &ctx, "undo", edit(json!({}))).unwrap();
        call(ed, &ctx, "redo", edit(json!({}))).unwrap();

        // Reads: the running game, or the edit place when asked.
        let read = json!({ "path": "Workspace.P", "properties": ["Transparency"] });
        assert_eq!(call(ed, &ctx, "get_properties", read.clone()).unwrap()["properties"]["Transparency"], 0);
        assert_eq!(call(ed, &ctx, "get_properties", edit(read)).unwrap()["properties"]["Transparency"], 0.5);
        let game = "return workspace.P.Transparency, workspace:FindFirstChild('Newer') == nil, workspace:FindFirstChild('Gone') ~= nil, require(game.ServerStorage.M)";
        let seen = call(ed, &ctx, "run_luau", json!({ "code": game, "target": "server" })).unwrap();
        assert_eq!(seen["returned"], json!([0, true, true, 1]), "the running game got an edit");

        ed.stop_play();
        assert_eq!(ed.game.doc.id, edit_id);
        let kept = "return workspace.P.Transparency, workspace:FindFirstChild('Newer') ~= nil, workspace:FindFirstChild('Gone') == nil, game.ServerStorage.M.Source";
        let seen = call(ed, &ctx, "run_luau", json!({ "code": kept })).unwrap();
        assert_eq!(seen["returned"], json!([0.5, true, true, "return 2"]));
        for _ in 0..5 {
            call(ed, &ctx, "undo", json!({})).unwrap();
        }
        let seen = call(ed, &ctx, "run_luau", json!({ "code": kept })).unwrap();
        assert_eq!(seen["returned"], json!([0, false, false, "return 1"]));
    }
}
