//! `rustudio mcp [--pid PID]`: an MCP server on stdin / stdout for clients
//! that start their servers themselves (`claude mcp add rustudio -- rustudio
//! mcp`). It opens no window: it finds the rustudio windows with MCP on
//! (sessions.rs) and forwards each tool call to one of them over its HTTP
//! endpoint, with the token from the MCP settings file.
//!
//! The tool list is this binary's own catalogue (so it is there even before
//! a window is open) plus two of the bridge's: `rustudio_windows` lists the
//! open windows and `rustudio_use_window` picks one by pid. Without a pick
//! it uses `--pid`, else the only window, and keeps it: each client (one
//! bridge each) stays on its window. With several windows open and none
//! picked, a call is refused rather than sent to the one updated last, as
//! two clients working at once then edited each other's places.
//!
//! `rustudio_start_playtest` needs no window: it plays a place file in a run
//! of this bridge's own (child.rs), which its calls then go to.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

use serde_json::{json, Value as J};

use super::server::PROTOCOL_VERSIONS;
use super::child::{self, Run};
use super::{sessions, settings};

pub(super) struct Bridge {
    pid: Option<u64>,
    token: String,
    /// The playtest this bridge started. Calls go to it while its pid is the
    /// one picked.
    run: Option<Run>,
    /// Its pid, also once it has ended.
    run_pid: Option<u64>,
}

fn result(id: &J, r: J) -> J {
    json!({ "jsonrpc": "2.0", "id": id, "result": r })
}

fn text(t: impl Into<String>, error: bool) -> J {
    json!({ "content": [{ "type": "text", "text": t.into() }], "isError": error })
}

/// POSTs one JSON-RPC message to a window; its JSON reply.
fn post(port: u16, token: &str, body: &J) -> Result<J, String> {
    let mut s = TcpStream::connect(("127.0.0.1", port)).map_err(|e| format!("can't reach 127.0.0.1:{port}: {e}"))?;
    let _ = s.set_read_timeout(Some(Duration::from_secs(25 * 60)));
    let body = body.to_string();
    write!(
        s,
        "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .map_err(|e| e.to_string())?;
    let mut raw = Vec::new();
    s.read_to_end(&mut raw).map_err(|e| e.to_string())?;
    let text = String::from_utf8_lossy(&raw);
    let (head, body) = text.split_once("\r\n\r\n").ok_or("an empty reply")?;
    let status = head.split_whitespace().nth(1).unwrap_or("");
    if status == "401" {
        return Err("the window refused the token: the bridge reads it from the MCP settings file; restart the bridge after changing it".into());
    }
    if !status.starts_with('2') {
        return Err(format!("HTTP {status}: {body}"));
    }
    serde_json::from_str(body).map_err(|e| format!("a reply that isn't JSON ({e})"))
}

impl Bridge {
    /// For the window `pid`, else the only one open, with the settings' token.
    pub(super) fn new(pid: Option<u64>) -> Self {
        let token = std::env::var("RUSTUDIO_MCP_TOKEN").ok().filter(|t| !t.is_empty()).unwrap_or_else(|| settings::McpSettings::load(settings::path().as_deref()).token);
        Bridge { pid, token, run: None, run_pid: None }
    }

    fn window(&self) -> Result<J, String> {
        if self.pid.is_some() && self.pid == self.run_pid {
            return Err("The playtest has ended. Start another with rustudio_start_playtest, or pick a window with rustudio_use_window (without a pid: the only one open).".into());
        }
        Self::choose(self.pid, sessions::list())
    }

    /// The picked window, else the only one; never a guess between several.
    fn choose(pid: Option<u64>, list: Vec<J>) -> Result<J, String> {
        if let Some(pid) = pid {
            return list
                .into_iter()
                .find(|v| v["pid"].as_u64() == Some(pid))
                .ok_or_else(|| format!("rustudio pid {pid} has no MCP on (closed, or MCP turned off); rustudio_windows lists the others"));
        }
        match list.len() {
            0 => Err("No rustudio window has MCP on. Open rustudio and turn MCP on (the MCP button in the top bar, beside Collaborate), or play a place file without a window with rustudio_start_playtest.".into()),
            1 => Ok(list.into_iter().next().unwrap_or_default()),
            n => {
                let open: Vec<String> = list.iter().map(|v| format!("{} ({})", v["pid"], v["title"].as_str().unwrap_or("?"))).collect();
                Err(format!("{n} rustudio windows are open: {}. Pick one with rustudio_use_window first (rustudio ctl: --pid PID), so this client can't edit another one's place.", open.join(", ")))
            }
        }
    }

    pub(super) fn call(&mut self, name: &str, args: &J) -> J {
        match name {
            "rustudio_windows" => {
                let run = self.run.as_ref().map(|r| json!({ "pid": r.pid(), "file": r.file }));
                let chosen = self.run.as_ref().map(Run::pid).filter(|p| self.pid == Some(*p));
                let chosen = chosen.or_else(|| self.window().ok()?["pid"].as_u64());
                text(
                    serde_json::to_string_pretty(&json!({ "windows": sessions::list(), "playtest": run, "using_pid": chosen, "how": "rustudio_use_window picks one by pid (rustudio ctl: --pid PID)" })).unwrap_or_default(),
                    false,
                )
            }
            "rustudio_use_window" => {
                let pid = args.get("pid").and_then(|p| p.as_u64());
                match pid {
                    None => {
                        self.pid = None;
                        text("No window picked: calls go to the only window open, and are refused while several are", false)
                    }
                    Some(p) if self.run.as_ref().is_some_and(|r| r.pid() == p) || sessions::list().iter().any(|v| v["pid"].as_u64() == Some(p)) => {
                        self.pid = Some(p);
                        text(format!("Using rustudio pid {p}"), false)
                    }
                    Some(p) => text(format!("No rustudio window with pid {p} has MCP on"), true),
                }
            }
            "rustudio_start_playtest" => self.start_playtest(args),
            _ => {
                if let Some(run) = self.run.as_mut().filter(|r| self.pid == Some(r.pid())) {
                    let r = run.call(name, args);
                    // Its pid stays picked: what the client calls next was meant
                    // for the playtest, not for a window that happens to be open.
                    if r.as_ref().map_or(true, |r| name == "stop" && r["isError"] != true) {
                        self.run = None;
                    }
                    return r.unwrap_or_else(|e| text(e, true));
                }
                let w = match self.window() {
                    Ok(w) => w,
                    Err(e) => return text(e, true),
                };
                // Stay on this window even if another one opens later.
                self.pid = w["pid"].as_u64();
                let port = w["port"].as_u64().unwrap_or(0) as u16;
                let msg = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": name, "arguments": args } });
                match post(port, &self.token, &msg) {
                    Ok(r) => match (r.get("result"), r.get("error")) {
                        (Some(res), _) => res.clone(),
                        (_, Some(e)) => text(format!("rustudio: {}", e["message"].as_str().unwrap_or("error")), true),
                        _ => text("rustudio sent an empty answer", true),
                    },
                    Err(e) => text(format!("rustudio pid {}: {e}", w["pid"]), true),
                }
            }
        }
    }

    fn start_playtest(&mut self, args: &J) -> J {
        let on = std::env::var("RUSTUDIO_MCP").is_ok_and(|v| !matches!(v.trim(), "" | "0"));
        if let Some(why) = child::refusal(&settings::McpSettings::load(settings::path().as_deref()), on) {
            return text(why, true);
        }
        let started = std::env::current_exe().map_err(|e| e.to_string()).and_then(|exe| Run::start(&exe, args));
        match started {
            Ok((_, r)) if r["isError"] == true => r,
            Ok((run, mut r)) => {
                self.pid = Some(run.pid());
                self.run_pid = self.pid;
                let note = format!("Playtest pid {} runs {}; calls go to it now. Its time stands still between calls: advance lets it go on, stop ends it.", run.pid(), run.file);
                r["content"].as_array_mut().into_iter().for_each(|c| c.push(json!({ "type": "text", "text": note })));
                self.run = Some(run);
                r
            }
            Err(e) => text(e, true),
        }
    }

    fn handle(&mut self, msg: &J) -> Option<J> {
        let id = msg.get("id")?.clone();
        let method = msg.get("method").and_then(|m| m.as_str()).unwrap_or("");
        let params = msg.get("params").cloned().unwrap_or(J::Null);
        Some(match method {
            "initialize" => {
                let asked = params.get("protocolVersion").and_then(|v| v.as_str()).unwrap_or(PROTOCOL_VERSIONS[0]);
                let version = PROTOCOL_VERSIONS.iter().find(|v| **v == asked).copied().unwrap_or(PROTOCOL_VERSIONS[0]);
                result(&id, json!({
                    "protocolVersion": version,
                    "capabilities": { "tools": { "listChanged": false } },
                    "serverInfo": { "name": "rustudio", "title": "Rustudio", "version": env!("CARGO_PKG_VERSION") },
                    "instructions": "Drives open Rustudio windows (a native Roblox Studio) live: the place tree, properties, scripts, Luau in edit / Play, Output, screenshots, MicroProfiler & Luau script profiling, Play / Stop, place files, asset uploading and Team Create. Calls go to one window: rustudio_windows lists them, rustudio_use_window picks one (else the only one, which the client then stays on). To test a place without a window, faster than real time: rustudio_start_playtest, then advance. Paths are GetFullName paths. On a live Team Create place writes reach every collaborator; script edits sync automatically in Live Scripting mode or become drafts when Collaborative Editing is enabled (team_create_commit_drafts, then team_create_wait).",
                }))
            }
            "ping" => result(&id, json!({})),
            "tools/list" => {
                let mut tools = super::tools::list();
                tools.push(json!({ "name": "rustudio_windows", "description": "Lists the open rustudio windows with MCP on (pid, title, place, mode, url) and which one calls go to.", "inputSchema": { "type": "object", "properties": {} }, "annotations": { "readOnlyHint": true } }));
                tools.push(json!({
                    "name": "rustudio_start_playtest",
                    "description": "Plays a place file without a window and in simulated time, as fast as the machine allows: server and client scripts, physics, GUI, input and replication all run. Needs no rustudio window. The following calls of this client go to it (run_luau, get_tree, read_output, screenshot, record_view, ...). Its time stands still between calls: `advance` lets it go on, with input, pictures and a video, and send_input or a run_luau that waits do for as long as they take. `stop` ends it, and so does the client disconnecting; starting another replaces it. The file is only read. Silent.",
                    "inputSchema": { "type": "object", "required": ["file"], "properties": {
                        "file": { "type": "string", "description": "The place (.rbxl / .rbxlx, absolute path)" },
                        "mode": { "enum": ["play", "run"], "description": "play: server and client (default); run: the server alone" },
                        "clients": { "type": "integer", "minimum": 1, "maximum": 8, "description": "Players (default 1)" },
                        "dt": { "type": ["string", "number"], "description": "Game seconds a step (default \"1/60\")" },
                        "window": { "type": "string", "description": "Size of the view and its pictures (default \"1280x720\")" },
                        "render": { "type": "boolean", "description": "false: draw nothing, with no GPU and no pictures (default true)" },
                    } },
                    "annotations": { "readOnlyHint": false },
                }));
                tools.push(json!({ "name": "rustudio_use_window", "description": "Sends the following calls to the rustudio window with this pid  Without a pick, calls go to the only window open and stay on it; with several open, pick one first.", "inputSchema": { "type": "object", "properties": { "pid": { "type": "integer" } } }, "annotations": { "readOnlyHint": true } }));
                result(&id, json!({ "tools": tools }))
            }
            "tools/call" => {
                let name = params.get("name").and_then(|n| n.as_str()).unwrap_or("");
                let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
                let r = self.call(name, &args);
                result(&id, r)
            }
            "resources/list" => result(&id, json!({ "resources": [] })),
            "prompts/list" => result(&id, json!({ "prompts": [] })),
            _ => json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": format!("Method not found: {method}") } }),
        })
    }
}

/// Ends the process when nobody reads its stdout any more: a client that was
/// killed during a long call. Only applies when stdout is a pipe or socket so
/// redirecting stdout to a regular file still drains queued calls cleanly.
#[cfg(unix)]
fn exit_with_reader() {
    use std::os::fd::AsFd;
    use std::os::unix::fs::FileTypeExt;
    let Ok(fd) = std::io::stdout().as_fd().try_clone_to_owned() else { return };
    let Ok(kind) = std::fs::File::from(fd).metadata().map(|m| m.file_type()) else { return };
    if !kind.is_fifo() && !kind.is_socket() {
        return;
    }
    let mut out = libc::pollfd { fd: libc::STDOUT_FILENO, events: 0, revents: 0 };
    // SAFETY: one pollfd, for the call alone.
    while unsafe { libc::poll(&mut out, 1, -1) } < 0 {}
    if out.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
        std::process::exit(0);
    }
}

/// Runs the bridge until stdin closes. `argv`: the arguments after `mcp`.
pub fn run(argv: &[String]) -> i32 {
    let pid = argv.iter().position(|a| a == "--pid").and_then(|i| argv.get(i + 1)).and_then(|p| p.parse().ok());
    let mut b = Bridge::new(pid);
    let (tx, lines) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in std::io::stdin().lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                return;
            }
        }
        // (the calls already sent are still answered)
        drop(tx);
        #[cfg(unix)]
        exit_with_reader();
    });
    let mut out = std::io::stdout();
    for line in lines {
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<J>(&line) {
            Ok(msg) => b.handle(&msg),
            Err(e) => Some(json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": format!("Parse error: {e}") } })),
        };
        if let Some(r) = reply {
            if writeln!(out, "{r}").and_then(|_| out.flush()).is_err() {
                break;
            }
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unpicked_client_never_guesses_between_windows() {
        let w = |pid: u64| json!({ "pid": pid, "port": 44755, "title": format!("w{pid}") });
        assert!(Bridge::choose(None, vec![]).is_err());
        assert_eq!(Bridge::choose(None, vec![w(7)]).unwrap()["pid"], 7);
        let two = Bridge::choose(None, vec![w(7), w(9)]).unwrap_err();
        assert!(two.contains("2 rustudio windows") && two.contains("rustudio_use_window"), "{two}");
        assert_eq!(Bridge::choose(Some(9), vec![w(7), w(9)]).unwrap()["pid"], 9);
        assert!(Bridge::choose(Some(5), vec![w(7)]).is_err());
    }

    #[test]
    fn the_bridge_lists_tools_without_a_window() {
        let dir = std::env::temp_dir().join(format!("rustudio-mcp-bridge-{}", std::process::id()));
        std::env::set_var("RUSTUDIO_MCP_SESSIONS", &dir);
        let mut b = Bridge { pid: None, token: "x".into(), run: None, run_pid: None };
        let init = b.handle(&json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-06-18" } })).unwrap();
        assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
        let list = b.handle(&json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" })).unwrap();
        let names: Vec<&str> = list["result"]["tools"].as_array().unwrap().iter().filter_map(|t| t["name"].as_str()).collect();
        assert!(names.contains(&"run_luau") && names.contains(&"rustudio_windows") && names.contains(&"rustudio_start_playtest"));
        let call = b.handle(&json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": { "name": "get_tree" } })).unwrap();
        assert_eq!(call["result"]["isError"], true);
        assert!(call["result"]["content"][0]["text"].as_str().unwrap().contains("No rustudio window has MCP on"));
        assert!(b.handle(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })).is_none());
    }
}
