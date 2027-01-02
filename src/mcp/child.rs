//! A run of a place that the stdio bridge starts for its client
//! (`rustudio_start_playtest`): another rustudio without a window, on
//! simulated time. This file has both ends of the pipe between them.
//!
//! The run takes calls on its stdin (`{"tool", "args"}`, a line each) and
//! answers on its stdout, so it needs no port and no token, and no other
//! client sees it among the windows. It ends with its stdin: when the bridge
//! goes, however that happened, so does the run.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};

use rustudio_core::time::{Duration, Instant};
use serde_json::{json, Value as J};

use super::exec::path_arg;
use super::server::{Job, ReplySink, ToolResult};
use super::settings::{Confirm, Group, McpSettings};

/// How long the run may take to close by itself once its bridge is gone. It
/// saves the driver's compiled shaders then, which the next start uses.
const CLOSE_S: u64 = 1;
/// As long as the bridge waits for a window (bridge.rs `post`).
const ANSWER_S: u64 = 25 * 60;
/// What the run said on stderr is kept for the message when it ends early.
const SAID: usize = 2000;

// -------------------------------------------------------------- in the run

/// The bridge's calls, for the UI thread.
pub(crate) struct Calls {
    pub(super) jobs: Receiver<Job>,
    gone: Arc<AtomicBool>,
}

impl Calls {
    pub(super) fn listen() -> Calls {
        let (tx, jobs) = channel();
        let gone = Arc::new(AtomicBool::new(false));
        let ended = gone.clone();
        let read = move || {
            for line in std::io::stdin().lines().map_while(Result::ok) {
                let Ok(mut call) = serde_json::from_str::<J>(&line) else { continue };
                let tool = call["tool"].as_str().unwrap_or_default().to_string();
                let job = Job { tool, args: call["args"].take(), client: "bridge".into(), reply: ReplySink::Bridge };
                if tx.send(job).is_err() {
                    break;
                }
            }
            ended.store(true, Ordering::Release);
            drop(tx);
            std::thread::sleep(Duration::from_secs(CLOSE_S));
            // In the middle of something long. (Not `exit`: its handlers would
            // take the GPU from the threads still using it.)
            #[cfg(unix)]
            unsafe {
                libc::_exit(0)
            }
            #[cfg(not(unix))]
            std::process::exit(0);
        };
        std::thread::Builder::new().name("mcp-bridge".into()).spawn(read).expect("the bridge's thread");
        Calls { jobs, gone }
    }

    pub(super) fn bridge_gone(&self) -> bool {
        self.gone.load(Ordering::Acquire)
    }
}

/// Dedicated line prefix separating bridge replies from stray stdout output.
const REPLY_PREFIX: &str = "\x1eRUSTUDIO_MCP_REPLY ";

pub(super) fn answer(r: &ToolResult) {
    let mut out = std::io::stdout().lock();
    // (a bridge that is gone: `listen` ends the run)
    let _ = writeln!(out, "{REPLY_PREFIX}{}", json!({ "content": r.content, "isError": r.is_error })).and_then(|_| out.flush());
}

fn parse_reply(line: &str) -> Option<J> {
    let body = line.strip_prefix(REPLY_PREFIX)?;
    let r = serde_json::from_str::<J>(body).ok()?;
    r.get("content").is_some().then_some(r)
}

// ----------------------------------------------------------- in the bridge

/// The run a bridge started.
pub(super) struct Run {
    child: Child,
    stdin: Option<ChildStdin>,
    answers: Receiver<J>,
    said: Arc<Mutex<String>>,
    pub(super) file: String,
}

/// Why the person's settings don't let a client start a run, if they don't.
/// It opens a place and plays it, so it needs what `open_place` and `play`
/// need in a window. `on`: RUSTUDIO_MCP turns MCP on for this process.
pub(super) fn refusal(s: &McpSettings, on: bool) -> Option<String> {
    if !s.enabled && !on {
        return Some("MCP is off in rustudio. Turn it on once (the MCP button in the top bar), or start the bridge with RUSTUDIO_MCP=1 in its environment.".into());
    }
    if let Some(g) = [Group::Places, Group::Play].into_iter().find(|g| !s.groups.allows(*g)) {
        return Some(format!("The \"{}\" tool group is off in rustudio (top bar > MCP > Allowed tools).", g.label()));
    }
    (s.confirm == Confirm::Writes)
        .then(|| "rustudio's MCP settings ask the person before every write, and a run without a window has nobody to ask (top bar > MCP > Allowed tools).".into())
}

/// The command line of a run, and the arguments of its `play` call.
fn command(a: &J) -> Result<(Vec<String>, J), String> {
    let file = path_arg(a, "file")?;
    if !file.is_file() {
        return Err(format!("{} doesn't exist", file.display()));
    }
    use rustudio_core::doc::{DocKind, Document};
    if !matches!(Document::kind_for(&file), Some((DocKind::Place, _))) {
        return Err(format!("{} is not a place file (.rbxl or .rbxlx)", file.display()));
    }
    let dt = match a.get("dt") {
        None | Some(J::Null) => "1/60".to_string(),
        Some(J::String(s)) => s.clone(),
        Some(v) => v.to_string(),
    };
    rustudio_core::sim_clock::parse_dt(&dt).ok_or_else(|| format!("dt: can't read {dt:?} (\"1/60\", 0.0166 or \"60hz\")"))?;
    let window = a.get("window").and_then(|w| w.as_str()).unwrap_or("1280x720");
    let side = |v: &str| v.parse::<u32>().is_ok_and(|v| (16..=8192).contains(&v));
    if !window.split_once('x').is_some_and(|(w, h)| side(w) && side(h)) {
        return Err(format!("window: can't read {window:?} (\"1280x720\")"));
    }
    let draw = a.get("render").and_then(|r| r.as_bool()).unwrap_or(true);
    let mut argv = vec![file.display().to_string()];
    argv.extend([if draw { "--headless" } else { "--no-render" }, "--no-ui", "--no-plugins", "--fixed-dt", &dt, "--window", window, "--mcp-child"].map(String::from));
    let play = match (a.get("clients").and_then(|c| c.as_u64()), a.get("mode").and_then(|m| m.as_str())) {
        (Some(n), _) if n > 1 => json!({ "mode": "server_clients", "clients": n }),
        (_, mode) => json!({ "mode": mode.unwrap_or("play") }),
    };
    Ok((argv, play))
}

impl Run {
    /// Starts the run and Play in it: the run and `play`'s answer.
    pub(super) fn start(exe: &Path, a: &J) -> Result<(Run, J), String> {
        let (argv, play) = command(a)?;
        let mut c = Command::new(exe);
        c.args(&argv).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            c.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
        }
        let mut child = c.spawn().map_err(|e| format!("{}: {e}", exe.display()))?;
        let stdin = child.stdin.take();
        let (tx, answers) = channel();
        let out = BufReader::new(child.stdout.take().expect("piped"));
        std::thread::spawn(move || {
            // (other lines are what rustudio prints)
            for r in out.lines().map_while(Result::ok).filter_map(|l| parse_reply(&l)) {
                if tx.send(r).is_err() {
                    break;
                }
            }
        });
        let said = Arc::new(Mutex::new(String::new()));
        let mut err = child.stderr.take().expect("piped");
        let keep = said.clone();
        std::thread::spawn(move || {
            let mut buf = [0; 4096];
            while let Ok(n @ 1..) = err.read(&mut buf) {
                let mut said = keep.lock().unwrap();
                said.push_str(&String::from_utf8_lossy(&buf[..n]));
                let cut = said.ceil_char_boundary(said.len().saturating_sub(SAID));
                said.drain(..cut);
            }
        });
        let mut run = Run { child, stdin, answers, said, file: argv[0].clone() };
        let r = run.call("play", &play)?;
        Ok((run, r))
    }

    pub(super) fn pid(&self) -> u64 {
        self.child.id() as u64
    }

    /// Sends a call and waits for its answer.
    pub(super) fn call(&mut self, tool: &str, args: &J) -> Result<J, String> {
        let sent = self.stdin.as_mut().is_some_and(|to| writeln!(to, "{}", json!({ "tool": tool, "args": args })).is_ok());
        let answer = if sent { self.answers.recv_timeout(Duration::from_secs(ANSWER_S)) } else { Err(RecvTimeoutError::Disconnected) };
        answer.map_err(|e| {
            let how = match e {
                RecvTimeoutError::Timeout => "didn't answer, so it was ended".to_string(),
                RecvTimeoutError::Disconnected => format!("ended ({})", self.child.wait().map_or_else(|e| e.to_string(), |s| s.to_string())),
            };
            format!("The playtest {how}. {}", self.said.lock().unwrap().trim())
        })
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        self.stdin = None;
        let end = Instant::now() + Duration::from_secs(CLOSE_S + 1);
        while Instant::now() < end && matches!(self.child.try_wait(), Ok(None)) {
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_needs_what_opening_and_playing_a_place_need() {
        let mut s = McpSettings { enabled: true, ..Default::default() };
        assert_eq!(refusal(&s, false), None);
        s.enabled = false;
        assert!(refusal(&s, false).is_some());
        assert_eq!(refusal(&s, true), None);
        for g in [Group::Places, Group::Play] {
            *s.groups.get_mut(g) = false;
            assert!(refusal(&s, true).unwrap().contains(g.label()));
            *s.groups.get_mut(g) = true;
        }
        s.confirm = Confirm::Writes;
        assert!(refusal(&s, true).is_some());
    }

    #[test]
    fn a_run_is_asked_for_with_checked_arguments() {
        let dir = std::env::temp_dir().join(format!("rustudio-child-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let place = dir.join("a.rbxl");
        std::fs::write(&place, "").unwrap();
        let ask = |more: J| {
            let mut a = json!({ "file": place.to_str().unwrap() });
            a.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            command(&a)
        };
        let (argv, play) = ask(json!({ "dt": "1/30", "render": false, "clients": 2 })).unwrap();
        assert_eq!(argv[1..], ["--no-render", "--no-ui", "--no-plugins", "--fixed-dt", "1/30", "--window", "1280x720", "--mcp-child"]);
        assert_eq!(play, json!({ "mode": "server_clients", "clients": 2 }));
        assert_eq!(ask(json!({ "mode": "run" })).unwrap().1, json!({ "mode": "run" }));
        for bad in [json!({ "dt": "fast" }), json!({ "window": "big" }), json!({ "file": "a.rbxl" }), json!({ "file": dir.to_str().unwrap() })] {
            assert!(ask(bad.clone()).is_err(), "{bad}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn stray_stdout_json_is_not_parsed_as_a_bridge_reply() {
        assert_eq!(parse_reply(r#"{"content":[]}"#), None);
        assert_eq!(
            parse_reply(&format!("{REPLY_PREFIX}{{\"content\":[],\"isError\":false}}")),
            Some(json!({ "content": [], "isError": false }))
        );
    }
}
