//! `rustudio test PLACE TEST.luau…`: runs each test in its own headless
//! Play session of the place, several at once, and writes a video, the
//! result and the Output of each (docs/AGENT-TESTS.md).
//!
//! Each test is a child `rustudio` process: the place in Play with a server
//! and a client, `--fixed-dt 1/60` (as fast as the machine draws, the same
//! game time on every run), the test file run on both sides at Play's
//! start (`--luau server` and `--luau client`), `--record` and `--result`.
//! The test ends itself with StudioTestService:EndTest(value) from the
//! server, or times out at `--seconds`. Runs are offline (RUSTUDIO_OFFLINE:
//! the asset cache only, no network) unless `--online`; `--prepare` first
//! plays the place once online to fill the cache. Scripts may send input
//! (RUSTUDIO_VIRTUAL_INPUT: VirtualInputManager).

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde_json::{json, Value as J};

const USAGE: &str = "\
usage: rustudio test PLACE TEST.luau|DIR… [options]

Runs each test in its own headless Play session of PLACE, several at once,
and writes DIR/<test>/video.mp4, result.json and output.log, then
DIR/summary.json. A test file runs on the server and on the client at
Play's start (RunService:IsServer() tells them apart); the server ends it
with game:GetService(\"StudioTestService\"):EndTest(value): true or
{ok = true, …} passes, anything else fails. A DIR argument runs its *.luau.

  --out DIR        where results go (default rustudio-tests/<date-time>)
  --jobs N         tests at once (default: half the CPU cores, at most 8)
  --seconds S      a test that hasn't ended by S seconds of game time
                   times out (default 60)
  --window WxH     the game view and video size (default 1280x720)
  --fps N          video frames per second (default 30)
  --no-video       no video (faster)
  --online         let tests reach the network (assets, HttpService);
                   by default they read only the asset cache
  --prepare        first play PLACE once online (10 s) to fill the asset cache
  --keep-going     (default) run every test even after a failure
  --              anything after it goes to each rustudio run as is

Exit code 0 when every test passed, 1 otherwise, 2 on a usage error.
";

/// Put before each test, on its first line.
const PRELUDE: &str = "if not game:GetService(\"RunService\"):IsServer() then while not game:GetService(\"Players\").LocalPlayer do task.wait() end end; ";

struct Options {
    place: PathBuf,
    tests: Vec<PathBuf>,
    out: PathBuf,
    jobs: usize,
    seconds: f64,
    window: String,
    fps: String,
    video: bool,
    online: bool,
    prepare: bool,
    extra: Vec<String>,
}

fn parse(args: &[String]) -> Result<Options, String> {
    let mut place: Option<PathBuf> = None;
    let mut tests = Vec::new();
    let mut out: Option<PathBuf> = None;
    let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2);
    let mut o = Options {
        place: PathBuf::new(),
        tests: Vec::new(),
        out: PathBuf::new(),
        jobs: (cores / 2).clamp(1, 8),
        seconds: 60.0,
        window: "1280x720".into(),
        fps: "30".into(),
        video: true,
        online: false,
        prepare: false,
        extra: Vec::new(),
    };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut value = |name: &str| it.next().cloned().ok_or_else(|| format!("{name} needs a value"));
        match a.as_str() {
            "-h" | "--help" => return Err(String::new()),
            "--out" => out = Some(PathBuf::from(value("--out")?)),
            "--jobs" => {
                o.jobs = value("--jobs")?.parse().ok().filter(|n| *n > 0).ok_or("--jobs: a number above 0")?;
            }
            "--seconds" => {
                o.seconds = value("--seconds")?.parse().ok().filter(|s: &f64| *s > 0.0).ok_or("--seconds: a number above 0")?;
            }
            "--window" => o.window = value("--window")?,
            "--fps" => o.fps = value("--fps")?,
            "--no-video" => o.video = false,
            "--online" => o.online = true,
            "--prepare" => o.prepare = true,
            "--keep-going" => {}
            "--" => {
                o.extra = it.by_ref().cloned().collect();
            }
            _ if a.starts_with("--") => return Err(format!("unknown option {a}")),
            _ if place.is_none() => place = Some(PathBuf::from(a)),
            _ => {
                let p = PathBuf::from(a);
                if p.is_dir() {
                    let mut found: Vec<PathBuf> = std::fs::read_dir(&p)
                        .map_err(|e| format!("{}: {e}", p.display()))?
                        .flatten()
                        .map(|e| e.path())
                        .filter(|f| f.extension().is_some_and(|x| x == "luau" || x == "lua"))
                        .collect();
                    found.sort();
                    tests.extend(found);
                } else {
                    tests.push(p);
                }
            }
        }
    }
    o.place = place.ok_or("no place given")?;
    if !o.place.is_file() {
        return Err(format!("{}: no such place file", o.place.display()));
    }
    if tests.is_empty() {
        return Err("no test given".into());
    }
    for t in &tests {
        if !t.is_file() {
            return Err(format!("{}: no such test file", t.display()));
        }
    }
    o.tests = tests;
    o.out = out.unwrap_or_else(|| {
        PathBuf::from("rustudio-tests").join(chrono::Local::now().format("%Y-%m-%d_%H-%M-%S").to_string())
    });
    Ok(o)
}

/// The tests' names: their file names without `.luau` / `.test`, made
/// unique with -2, -3…
fn names(tests: &[PathBuf]) -> Vec<String> {
    let mut seen: Vec<String> = Vec::new();
    tests
        .iter()
        .map(|t| {
            let stem = t.file_name().and_then(|n| n.to_str()).unwrap_or("test");
            let base = stem.trim_end_matches(".luau").trim_end_matches(".lua").trim_end_matches(".test").to_string();
            let mut name = base.clone();
            let mut n = 1;
            while seen.contains(&name) {
                n += 1;
                name = format!("{base}-{n}");
            }
            seen.push(name.clone());
            name
        })
        .collect()
}

/// pass / fail / timeout / error, and why, from a run's --result.
pub fn verdict(result: Option<&J>) -> (&'static str, String) {
    let Some(r) = result else {
        return ("error", "the run wrote no result (it crashed or couldn't start)".into());
    };
    match r.get("ended").and_then(J::as_str) {
        Some("EndTest") => {
            let v = r.get("end_test_value").cloned().unwrap_or(J::Null);
            let passed = match &v {
                J::Bool(b) => *b,
                J::String(s) => matches!(s.to_ascii_lowercase().as_str(), "ok" | "pass" | "passed"),
                J::Object(o) => {
                    o.get("ok").or_else(|| o.get("passed")).and_then(J::as_bool).unwrap_or(false)
                }
                _ => false,
            };
            let why = match &v {
                J::Object(o) => o
                    .get("reason")
                    .or_else(|| o.get("message"))
                    .and_then(J::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| v.to_string()),
                _ => v.to_string(),
            };
            if passed {
                ("pass", why)
            } else {
                ("fail", why)
            }
        }
        Some("seconds") => {
            // (an error in the test's own code, `harness:LINE`, is most
            // likely why it never ended)
            let error = r.get("output").and_then(J::as_array).and_then(|lines| {
                lines.iter().find_map(|l| {
                    let text = l.get("text").and_then(J::as_str)?;
                    (l.get("level").and_then(J::as_str) == Some("error") && text.contains("harness:")).then(|| text.to_string())
                })
            });
            match error {
                Some(e) => ("timeout", format!("the test didn't call EndTest before --seconds; it failed: {e}")),
                None => ("timeout", "the test didn't call EndTest before --seconds".into()),
            }
        }
        Some(other) => ("error", format!("the run ended on {other}")),
        None => ("error", "the result has no end".into()),
    }
}

fn run_one(exe: &Path, o: &Options, test: &Path, dir: &Path) -> J {
    let _ = std::fs::create_dir_all(dir);
    let started = Instant::now();
    // The test as it runs: on the client it starts once Players.LocalPlayer
    // is there, as a LocalScript's does (the client's Luau runs at Play's
    // start, before the player joined). The wait shares the file's first
    // line, so error lines are the file's.
    let source = std::fs::read_to_string(test).unwrap_or_default();
    let wrapped = dir.join("test.luau");
    let _ = std::fs::write(&wrapped, format!("{PRELUDE}{source}"));
    let luau = format!("{}@0", wrapped.display());
    let mut cmd = Command::new(exe);
    cmd.arg(&o.place)
        .args(["--headless", "--no-plugins", "--play-only", "--fixed-dt", "1/60", "--from-play"])
        .args(["--seconds", &o.seconds.to_string(), "--window", &o.window])
        .arg("--result")
        .arg(dir.join("result.json"))
        .arg("--log")
        .arg(dir.join("output.log"))
        .args(["--luau", "server", &luau, "--luau", "client", &luau]);
    if o.video {
        cmd.arg("--record").arg(dir.join("video.mp4")).args(["--record-fps", &o.fps]);
    }
    cmd.args(&o.extra)
        .env("RUSTUDIO_VIRTUAL_INPUT", "1")
        .env("RUSTUDIO_DETERMINISTIC", "1")
        .env("RUSTUDIO_NO_UPDATE_CHECK", "1")
        .stdin(Stdio::null());
    if !o.online {
        cmd.env("RUSTUDIO_OFFLINE", "1");
    }
    let stdout = std::fs::File::create(dir.join("stdout.txt")).ok();
    let stderr = std::fs::File::create(dir.join("stderr.txt")).ok();
    cmd.stdout(stdout.map(Stdio::from).unwrap_or_else(Stdio::null));
    cmd.stderr(stderr.map(Stdio::from).unwrap_or_else(Stdio::null));
    let status = cmd.status();
    let result: Option<J> = std::fs::read_to_string(dir.join("result.json")).ok().and_then(|t| serde_json::from_str(&t).ok());
    let (status_word, why) = match (&status, &result) {
        (Err(e), _) => ("error", format!("couldn't start rustudio: {e}")),
        _ => verdict(result.as_ref()),
    };
    let r = result.as_ref();
    json!({
        "status": status_word,
        "why": why,
        "test": test,
        "game_seconds": r.and_then(|r| r.get("seconds")).cloned().unwrap_or(J::Null),
        "wall_seconds": (started.elapsed().as_secs_f64() * 10.0).round() / 10.0,
        "end_test_value": r.and_then(|r| r.get("end_test_value")).cloned().unwrap_or(J::Null),
        "errors": r.and_then(|r| r.get("errors")).cloned().unwrap_or(J::Null),
        "warnings": r.and_then(|r| r.get("warnings")).cloned().unwrap_or(J::Null),
        "video": r.and_then(|r| r.get("video")).cloned().unwrap_or(J::Null),
        "result": dir.join("result.json"),
        "log": dir.join("output.log"),
        "exit_code": status.ok().and_then(|s| s.code()),
    })
}

/// Plays the place once online so its assets reach the cache the offline
/// test runs read.
fn prepare(exe: &Path, o: &Options) {
    eprintln!("preparing: playing {} online to fill the asset cache…", o.place.display());
    let status = Command::new(exe)
        .arg(&o.place)
        .args(["--headless", "--no-plugins", "--play-only", "--fixed-dt", "1/60", "--from-play", "--seconds", "10"])
        .args(["--window", &o.window])
        .env("RUSTUDIO_DETERMINISTIC", "1")
        .env("RUSTUDIO_NO_UPDATE_CHECK", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    if !status.as_ref().is_ok_and(|s| s.success()) {
        eprintln!("preparing: the run failed ({status:?}); tests go on with the cache as it is");
    }
}

/// `rustudio test …` (argv after "test"): the exit code.
pub fn main(args: &[String]) -> i32 {
    let o = match parse(args) {
        Ok(o) => o,
        Err(e) if e.is_empty() => {
            print!("{USAGE}");
            return 0;
        }
        Err(e) => {
            eprint!("rustudio test: {e}\n\n{USAGE}");
            return 2;
        }
    };
    let exe = match std::env::current_exe() {
        Ok(e) => e,
        Err(e) => {
            eprintln!("rustudio test: can't find this program: {e}");
            return 2;
        }
    };
    if let Err(e) = std::fs::create_dir_all(&o.out) {
        eprintln!("rustudio test: can't make {}: {e}", o.out.display());
        return 2;
    }
    if o.prepare {
        prepare(&exe, &o);
    }
    let started = Instant::now();
    let names = names(&o.tests);
    let queue: Arc<Mutex<VecDeque<usize>>> = Arc::new(Mutex::new((0..o.tests.len()).collect()));
    let results: Arc<Mutex<Vec<Option<J>>>> = Arc::new(Mutex::new(vec![None; o.tests.len()]));
    let o = Arc::new(o);
    let jobs = o.jobs.min(o.tests.len());
    eprintln!("running {} test(s), {jobs} at once, into {}", o.tests.len(), o.out.display());
    std::thread::scope(|s| {
        for _ in 0..jobs {
            let (queue, results, o, exe, names) = (queue.clone(), results.clone(), o.clone(), exe.clone(), &names);
            s.spawn(move || loop {
                let Some(i) = queue.lock().unwrap().pop_front() else { break };
                let dir = o.out.join(&names[i]);
                let mut r = run_one(&exe, &o, &o.tests[i], &dir);
                r["name"] = J::String(names[i].clone());
                let word = r["status"].as_str().unwrap_or("?").to_ascii_uppercase();
                eprintln!(
                    "{word:<7} {:<28} {:>6} s  {}",
                    names[i],
                    r["wall_seconds"],
                    if word == "PASS" { String::new() } else { r["why"].as_str().unwrap_or("").to_string() }
                );
                results.lock().unwrap()[i] = Some(r);
            });
        }
    });
    let results: Vec<J> = results.lock().unwrap().iter().map(|r| r.clone().unwrap_or(J::Null)).collect();
    let passed = results.iter().filter(|r| r["status"] == "pass").count();
    let summary = json!({
        "place": o.place,
        "passed": passed,
        "failed": results.len() - passed,
        "wall_seconds": (started.elapsed().as_secs_f64() * 10.0).round() / 10.0,
        "jobs": jobs,
        "tests": results,
    });
    let path = o.out.join("summary.json");
    if let Err(e) = std::fs::write(&path, serde_json::to_string_pretty(&summary).unwrap_or_default()) {
        eprintln!("rustudio test: can't write {}: {e}", path.display());
    }
    eprintln!(
        "{passed}/{} passed in {:.1} s — {}",
        summary["tests"].as_array().map_or(0, Vec::len),
        started.elapsed().as_secs_f64(),
        path.display()
    );
    i32::from(passed != summary["tests"].as_array().map_or(0, Vec::len))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ended(value: J) -> J {
        json!({"ended": "EndTest", "end_test_value": value})
    }

    #[test]
    fn end_test_values_pass_or_fail() {
        assert_eq!(verdict(Some(&ended(json!(true)))).0, "pass");
        assert_eq!(verdict(Some(&ended(json!({"ok": true})))).0, "pass");
        assert_eq!(verdict(Some(&ended(json!("passed")))).0, "pass");
        assert_eq!(verdict(Some(&ended(json!(false)))).0, "fail");
        assert_eq!(verdict(Some(&ended(json!({"ok": false, "reason": "no egg"})))), ("fail", "no egg".to_string()));
        assert_eq!(verdict(Some(&ended(J::Null))).0, "fail");
        assert_eq!(verdict(Some(&json!({"ended": "seconds"}))).0, "timeout");
        let errored = json!({"ended": "seconds", "output": [
            {"level": "error", "text": "[Server] Script error elsewhere"},
            {"level": "error", "text": "[Client] harness:6: boom"},
        ]});
        assert!(verdict(Some(&errored)).1.ends_with("harness:6: boom"));
        assert_eq!(verdict(None).0, "error");
    }

    #[test]
    fn names_drop_the_extensions_and_stay_unique() {
        let n = names(&[PathBuf::from("a/breed.test.luau"), PathBuf::from("b/breed.luau"), PathBuf::from("fight.lua")]);
        assert_eq!(n, ["breed", "breed-2", "fight"]);
    }
}
