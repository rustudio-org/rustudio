//! Play faster than real time: the playtest `rustudio mcp` starts for an
//! agent, whose time only goes on when asked, and the command line's runs.
//! Nothing is drawn here (--no-render); src/clip.rs tests when pictures are
//! taken.

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};

use serde_json::{json, Value as J};

const PLACE: &str = r#"<roblox version="4">
<Item class="Workspace" referent="1"><Properties><string name="Name">Workspace</string></Properties></Item>
<Item class="ServerScriptService" referent="3"><Properties><string name="Name">ServerScriptService</string></Properties>
<Item class="Script" referent="4"><Properties><string name="Name">Server</string><ProtectedString name="Source"><![CDATA[
game:BindToClose(function()
	task.wait(2)
	print("[server] closed")
end)
]]></ProtectedString></Properties></Item></Item>
<Item class="StarterPlayer" referent="5"><Properties><string name="Name">StarterPlayer</string></Properties>
<Item class="StarterPlayerScripts" referent="6"><Properties><string name="Name">StarterPlayerScripts</string></Properties>
<Item class="LocalScript" referent="7"><Properties><string name="Name">Keys</string><ProtectedString name="Source"><![CDATA[
local input = game:GetService("UserInputService")
input.InputBegan:Connect(function(i) print("[key] " .. i.KeyCode.Name, "down", time()) end)
input.InputEnded:Connect(function(i) print("[key] " .. i.KeyCode.Name, "up", time()) end)
]]></ProtectedString></Properties></Item></Item></Item>
</roblox>"#;

/// A directory of its own for one test: the place, and the run's home.
struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("rustudio-fast-play-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("place.rbxlx"), PLACE).unwrap();
        Self(dir)
    }

    fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    /// rustudio with nothing of the user's, and no Studio content.
    fn rustudio(&self) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_rustudio"));
        c.current_dir(&self.0).env("HOME", &self.0);
        for (var, dir) in [("XDG_CONFIG_HOME", "config"), ("XDG_DATA_HOME", "data"), ("XDG_CACHE_HOME", "cache"), ("XDG_STATE_HOME", "state")] {
            c.env(var, self.file(dir));
        }
        for var in ["RUSTUDIO_STUDIO_DIR", "RUSTUDIO_CONTENT_DIR", "RUSTUDIO_BUILTIN_PLUGINS_DIR", "RUSTUDIO_MCP_TOKEN"] {
            c.env_remove(var);
        }
        c.env("RUSTUDIO_NO_SESSION", "1").env("RUSTUDIO_NO_STUDIO_FETCH", "1").env("RUSTUDIO_OFFLINE", "1");
        c.env("RUSTUDIO_MCP_SETTINGS", self.file("mcp.json"));
        c
    }

    fn exit(&self, args: &[&str]) -> (Option<i32>, String) {
        let out = self.rustudio().args(args).output().expect("run rustudio");
        (out.status.code(), String::from_utf8_lossy(&out.stderr).into_owned())
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// An MCP client with a bridge of its own.
struct Client {
    bridge: Child,
    answers: std::io::Lines<BufReader<std::process::ChildStdout>>,
}

impl Client {
    fn new(dir: &Dir) -> Self {
        let mut c = dir.rustudio();
        c.arg("mcp").env("RUSTUDIO_MCP", "1").stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut bridge = c.spawn().expect("run the bridge");
        let answers = BufReader::new(bridge.stdout.take().unwrap()).lines();
        Self { bridge, answers }
    }

    fn call(&mut self, tool: &str, args: J) -> Result<J, String> {
        let call = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": tool, "arguments": args } });
        writeln!(self.bridge.stdin.as_mut().unwrap(), "{call}").unwrap();
        let answer: J = serde_json::from_str(&self.answers.next().unwrap().unwrap()).unwrap();
        let r = &answer["result"];
        let text = r["content"][0]["text"].as_str().unwrap_or_default();
        if r["isError"] == true { Err(text.into()) } else { Ok(serde_json::from_str(text).unwrap_or_else(|_| json!(text))) }
    }

    fn start(&mut self, dir: &Dir) -> u32 {
        self.call("rustudio_start_playtest", json!({ "file": dir.file("place.rbxlx"), "render": false })).unwrap();
        let windows = self.call("rustudio_windows", json!({})).unwrap();
        assert_eq!(windows["windows"], json!([]), "no window for other clients");
        windows["playtest"]["pid"].as_u64().unwrap() as u32
    }

    fn time(&mut self) -> f64 {
        self.call("run_luau", json!({ "code": "return time()", "target": "server" })).unwrap()["returned"][0].as_f64().unwrap()
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.bridge.kill();
        let _ = self.bridge.wait();
    }
}

#[test]
fn a_playtest_only_goes_on_when_asked() {
    let dir = Dir::new("steps");
    let mut c = Client::new(&dir);
    c.start(&dir);
    let near = |a: f64, b: f64| (a - b).abs() < 0.02;

    let start = c.time();
    std::thread::sleep(std::time::Duration::from_millis(400));
    assert_eq!(c.time(), start, "time passed between two calls");
    let r = c.call("advance", json!({ "seconds": 2.5 })).unwrap();
    assert_eq!(r["advanced"], 2.5);
    assert!(near(c.time(), start + 2.5));

    // A key held a second is held a second of the game.
    c.call("send_input", json!({ "steps": [{ "key": "Q", "hold": 1 }] })).unwrap();
    assert!(near(c.time(), start + 3.6), "{}", c.time());
    let lines = c.call("read_output", json!({ "contains": "[key] Q" })).unwrap();
    let at = |i: usize| -> f64 {
        let line = lines["lines"][i]["text"].as_str().unwrap();
        line.split_whitespace().filter_map(|w| w.parse().ok()).next().unwrap()
    };
    assert!(near(at(1) - at(0), 1.0), "{lines}");

    // Down in one step, up in a later one.
    c.call("advance", json!({ "seconds": 0.5, "steps": [{ "key": "E", "hold": 1 }] })).unwrap();
    let r = c.call("advance", json!({ "seconds": 1 })).unwrap();
    assert!(r["output"].to_string().contains("[key] E up") && !r["output"].to_string().contains("down"), "{r}");

    // Luau that waits lets as much time pass as it waits for.
    let before = c.time();
    let r = c.call("run_luau", json!({ "code": "print('a') task.wait(3) return 1", "target": "server" })).unwrap();
    assert!(r["returned"] == json!([1]) && r["output"].to_string().contains("a"), "{r}");
    assert!(near(c.time(), before + 3.0));

    assert!(c.call("advance", json!({ "seconds": 1, "shots": [0.5] })).unwrap_err().contains("draws nothing"));
    let r = c.call("stop", json!({})).unwrap();
    assert!(r["output"].to_string().contains("[server] closed"), "BindToClose: {r}");
    assert!(c.call("get_tree", json!({})).unwrap_err().contains("has ended"));
    assert_eq!(std::fs::read_to_string(dir.file("place.rbxlx")).unwrap(), PLACE, "the place file is only read");
}

#[cfg(target_os = "linux")]
#[test]
fn a_playtest_ends_with_its_client() {
    let dir = Dir::new("ends");
    let gone = |pid: u32| {
        let end = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while std::path::Path::new(&format!("/proc/{pid}")).exists() {
            assert!(std::time::Instant::now() < end, "the playtest outlived its bridge");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    };
    // The bridge is killed.
    let mut c = Client::new(&dir);
    let run = c.start(&dir);
    drop(c);
    gone(run);
    // The client is, in the middle of a call: its ends of the pipes close.
    let mut c = Client::new(&dir);
    let run = c.start(&dir);
    let long = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": "advance", "arguments": { "seconds": 3600, "timeout": 600 } } });
    writeln!(c.bridge.stdin.as_mut().unwrap(), "{long}").unwrap();
    std::thread::sleep(std::time::Duration::from_millis(300));
    let mut bridge = c.bridge.stdin.take().map(|_| std::mem::replace(&mut c.bridge, Command::new("true").spawn().unwrap())).unwrap();
    drop(c);
    gone(run);
    bridge.wait().unwrap();
}

/// Without Studio's content the built-in tools' icons are missing, which is
/// no error of the place. A plugin's bad icon is one, and so is a script's
/// error.
#[test]
fn only_errors_of_the_run_fail_it() {
    let dir = Dir::new("errors");
    let run = ["place.rbxlx", "--no-render", "--play-only", "--from-play", "--fixed-dt", "1/60", "--seconds", "2", "--fail-on-error"];
    let (code, err) = dir.exit(&run);
    assert_eq!(code, Some(0), "{err}");
    let plugin = "plugin:CreateToolbar('T'):CreateButton('B', '', 'rbxasset://no/such/icon.png')";
    std::fs::write(dir.file("bad.lua"), plugin).unwrap();
    let (code, err) = dir.exit(&[&run[..], &["--plugin", "bad.lua"]].concat());
    assert!(code == Some(1) && err.contains("Unable to load plugin icon: rbxasset://no/such/icon.png"), "{code:?}: {err}");
    std::fs::write(dir.file("bad.luau"), "error('on purpose')").unwrap();
    let (code, err) = dir.exit(&["place.rbxlx", "--fast-play", "--no-render", "--seconds", "2", "--luau", "server", "bad.luau@1", "--fail-on-error"]);
    assert!(code == Some(1) && err.contains("on purpose"), "{code:?}: {err}");
}

#[test]
fn a_fast_run_says_what_it_cannot_do() {
    let dir = Dir::new("refusals");
    std::fs::write(dir.file("broken.rbxl"), b"not a roblox place").unwrap();
    let cases: [(&[&str], &str); 4] = [
        (&["broken.rbxl", "--fast-play", "--no-render", "--seconds", "1"], "could not open broken.rbxl"),
        (&["place.rbxlx", "--fast-play", "--no-render", "--seconds", "1", "--record", "a.gif"], "--no-render"),
        (&["place.rbxlx", "--fast-play", "--record", "a.gif"], "say how long"),
        (&["place.rbxlx", "--fast-play", "--seconds", "1", "--record", "a.txt"], ".mp4"),
    ];
    for (args, message) in cases {
        let (code, err) = dir.exit(args);
        assert!(code == Some(2) && err.contains(message), "{args:?}: {code:?}: {err}");
    }
    // With MCP off in the settings, the bridge starts nothing.
    let mut c = dir.rustudio();
    let mut bridge = c.arg("mcp").env_remove("RUSTUDIO_MCP").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let call = json!({ "id": 1, "method": "tools/call", "params": { "name": "rustudio_start_playtest", "arguments": { "file": dir.file("place.rbxlx") } } });
    writeln!(bridge.stdin.take().unwrap(), "{call}").unwrap();
    let out = bridge.wait_with_output().unwrap();
    assert!(String::from_utf8_lossy(&out.stdout).contains("MCP is off"), "{out:?}");
}
