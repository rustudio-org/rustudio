//! Discovery: each window with MCP on keeps `<pid>.json` (pid, port, url,
//! title, place, mode) in `~/.cache/rustudio/mcp/sessions/`, so an agent
//! (session_info) or the stdio bridge (`rustudio mcp`) can tell the open
//! windows apart. Entries whose window is gone (it crashed, or its process id
//! is another process's now) are skipped and removed.

use std::path::{Path, PathBuf};

use serde_json::Value as J;

pub fn dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("RUSTUDIO_MCP_SESSIONS") {
        return Some(PathBuf::from(d));
    }
    Some(dirs::cache_dir()?.join("rustudio").join("mcp").join("sessions"))
}

/// The windows with MCP on, newest file first.
pub fn list() -> Vec<J> {
    dir().map(|d| list_in(&d)).unwrap_or_default()
}

fn list_in(dir: &Path) -> Vec<J> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut out: Vec<(std::time::SystemTime, J)> = Vec::new();
    for e in rd.flatten() {
        let p = e.path();
        if p.extension().is_none_or(|x| x != "json") {
            continue;
        }
        let Some(v) = std::fs::read_to_string(&p).ok().and_then(|t| serde_json::from_str::<J>(&t).ok()) else { continue };
        let Ok(written) = e.metadata().and_then(|m| m.modified()) else { continue };
        let pid = v.get("pid").and_then(|p| p.as_u64()).and_then(|p| u32::try_from(p).ok());
        if !pid.is_some_and(|pid| rustudio_core::platform::session_alive(pid, written)) {
            let _ = std::fs::remove_file(&p);
            continue;
        }
        out.push((written, v));
    }
    out.sort_by_key(|b| std::cmp::Reverse(b.0));
    out.into_iter().map(|(_, v)| v).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, SystemTime};

    #[test]
    fn only_windows_still_running_are_listed() {
        let dir = std::env::temp_dir().join(format!("rustudio-mcp-sessions-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let write = |name: &str, pid: u32, written: SystemTime| {
            let file = dir.join(name);
            std::fs::write(&file, serde_json::json!({ "pid": pid, "title": name }).to_string()).unwrap();
            std::fs::File::options().write(true).open(&file).unwrap().set_modified(written).unwrap();
            file
        };
        let now = SystemTime::now();
        let me = std::process::id();
        let open = write("open.json", me, now);
        // No system gives a process this id.
        let crashed = write("crashed.json", i32::MAX as u32, now);
        // This process has the id, but started after the window wrote its file.
        let reused = write("reused.json", me, now - Duration::from_secs(30 * 86400));
        let titles: Vec<J> = list_in(&dir).into_iter().map(|mut v| v["title"].take()).collect();
        assert_eq!(titles, ["open.json"]);
        assert!(open.exists() && !crashed.exists() && !reused.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
