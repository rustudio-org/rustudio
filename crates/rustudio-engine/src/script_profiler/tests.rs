use super::*;
use crate::runtime::{RunMode, Runtime, World};
use rustudio_core::log::Level;
use rbx_dom_weak::InstanceBuilder;
use rustudio_core::doc::Document;

/// Aborts the test process if a run takes over 90 s (a hang must never
/// hold a shared build lock); disarmed when dropped.
struct Watchdog(Option<std::sync::mpsc::Sender<()>>);

impl Watchdog {
    fn arm(name: &str) -> Watchdog {
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let name = name.to_string();
        std::thread::spawn(move || {
            if let Err(std::sync::mpsc::RecvTimeoutError::Timeout) = rx.recv_timeout(std::time::Duration::from_secs(90)) {
                eprintln!("script_profiler test run {name:?} hung for 90 s: aborting");
                std::process::abort();
            }
        });
        Watchdog(Some(tx))
    }
}

impl Drop for Watchdog {
    fn drop(&mut self) {
        if let Some(tx) = self.0.take() {
            let _ = tx.send(());
        }
    }
}

/// The samples so far with a function named `name` on the stack.
fn samples_in(name: &str) -> u64 {
    let s = state();
    let is_named = |n: &&Node| {
        let f = &s.funcs[n.func as usize];
        s.names.str(f.name).as_ref() == name
    };
    s.nodes.iter().filter(is_named).map(|n| n.total_samples).sum()
}

/// Runs `src` as a server Script named `name` for `frames` steps. It can ask
/// `samples_in(name)`, to work until it was sampled however long that takes.
fn run(name: &str, src: &str, frames: usize) -> Vec<(Level, String)> {
    let _watchdog = Watchdog::arm(name);
    let mut d = Document::new_place();
    let root = d.dom.root_ref();
    let sss = d.find_child(root, "ServerScriptService").unwrap();
    let s = d.dom.insert(sss, InstanceBuilder::new("Script").with_name(name).with_property("Source", src.to_string()));
    let rt = Runtime::new().unwrap();
    rt.enter(World::new(d, RunMode::Run));
    rt.bind_globals().unwrap();
    let samples = rt.lua.create_function(|_, name: String| Ok(samples_in(&name))).unwrap();
    rt.lua.globals().set("samples_in", samples).unwrap();
    rt.run_script(s);
    for _ in 0..frames {
        rt.step(1.0 / 60.0);
    }
    rt.leave().output
}

// (level 1 keeps the small functions the tests look for: -O2 inlines them)
const HOT: &str = r#"--!optimize 1
local function hot(n)
    local x = 0
    for i = 1, n do
        x = x + math.sin(i) * math.cos(i)
    end
    return x
end

local function middle(n)
    return hot(n)
end

local b = Instance.new("BindableEvent")
b.Event:Connect(function(n)
    debug.profilebegin("bind-work")
    middle(n)
    debug.profileend()
end)

local began = os.clock()
repeat middle(50000) until samples_in("hot") >= 40
-- A C function calling back into Lua: sampled with the name its call
-- site used (table.sort, through GETIMPORT).
while samples_in("table.sort") == 0 do
    local t = {}
    for i = 1, 300 do t[i] = (i * 7919) % 301 end
    table.sort(t, function(a, b) return math.sin(a) < math.sin(b) end)
end
local worked = (os.clock() - began) * 1000
for _ = 1, 3 do
    task.wait()
    b:Fire(50000)
end
print("DONE", worked)
"#;

#[test]
fn records_scripts_functions_entries_markers_and_heap() {
    start_recording(false);
    set_sample_hz(4000);
    let out = run("ProfHot", HOT, 12);
    // The ms the script's first run took by its own clock.
    let worked = out.iter().find_map(|(_, s)| s.split("DONE").nth(1)?.split_whitespace().next()?.parse::<f64>().ok());
    let worked = worked.unwrap_or_else(|| panic!("{out:?}"));
    let snap = snapshot();
    let row = snap
        .scripts
        .iter()
        .find(|s| s.path.ends_with("ServerScriptService.ProfHot"))
        .unwrap_or_else(|| panic!("no script row: {:#?}", snap.scripts));
    assert_eq!(row.vm, VmKind::Server);
    assert!(row.self_ms > worked, "{worked} ms: {row:?}");
    assert!(row.resumes >= 4, "{row:?}");
    assert!(row.max_ms >= row.avg_ms);
    let kinds: Vec<EntryKind> = row.entries.iter().map(|e| e.kind).collect();
    assert!(kinds.contains(&EntryKind::Start), "{kinds:?}");
    assert!(kinds.contains(&EntryKind::Timer), "{kinds:?}");
    let ev = row.entries.iter().find(|e| e.kind == EntryKind::Event).expect("event entry");
    assert_eq!(ev.calls, 3);
    assert_eq!(ev.event.as_deref(), Some("Event"));
    // The handler resumes nest inside the timer resume: self excludes them.
    assert!(row.total_ms >= row.self_ms);

    // Sampled functions: `hot` with its defining line and a hot line in it.
    let hot = snap
        .functions
        .iter()
        .find(|f| f.script.ends_with("ProfHot") && &*f.name == "hot")
        .unwrap_or_else(|| panic!("no hot fn: {:#?}", &snap.functions[..snap.functions.len().min(10)]));
    assert_eq!(hot.line, 2);
    // The script worked in `hot` until that had 40 samples, and in the rest
    // until one landed: `hot` holds the most, however fast the machine is.
    assert!(hot.self_samples >= 40, "{hot:?}");
    let busiest = snap.functions.iter().filter(|f| f.script.ends_with("ProfHot")).map(|f| f.self_samples).max().unwrap_or(0);
    assert_eq!(hot.self_samples, busiest, "{hot:?}");
    assert!(hot.hot_lines.first().is_some_and(|(l, _)| (3..=7).contains(l)), "{hot:?}");
    let middle = snap.functions.iter().find(|f| f.script.ends_with("ProfHot") && &*f.name == "middle").unwrap();
    assert!(middle.total_samples >= hot.self_samples / 2, "{middle:?} vs {hot:?}");
    assert!(middle.total_ms >= middle.self_ms);

    // Tree: middle is a parent of hot under the ProfHot root.
    let i_hot = snap
        .tree
        .iter()
        .position(|n| n.script.ends_with("ProfHot") && &*n.name == "hot" && n.parent.is_some())
        .expect("hot in tree");
    let parent = snap.tree[snap.tree[i_hot].parent.unwrap() as usize].clone();
    assert_eq!(&*parent.name, "middle");

    let mark = snap.markers.iter().find(|m| &*m.label == "bind-work").expect("marker");
    assert_eq!(mark.calls, 3);
    assert!(mark.script.as_deref().is_some_and(|s| s.ends_with("ProfHot")), "{mark:?}");

    // A sampled C frame keeps the name its call site used.
    assert!(
        snap.functions.iter().any(|f| f.c && &*f.name == "table.sort" && f.total_samples > 0),
        "{:#?}",
        snap.functions.iter().filter(|f| f.c).collect::<Vec<_>>()
    );
    let folded = snap.folded();
    assert!(folded.lines().any(|l| l.contains("middle (") && l.contains(";hot (")), "{folded}");
}

#[test]
fn heap_is_polled_per_script() {
    set_live(true);
    // Poll every frame: a fast machine runs these 40 frames inside one 500 ms interval.
    super::HEAP_POLL_MS.store(0, std::sync::atomic::Ordering::Relaxed);
    let out = run(
        "ProfHeap",
        r#"
        _G.keep = {}
        for i = 1, 20000 do _G.keep[i] = {i, tostring(i)} end
        local keep2 = {}
        for i = 1, 20000 do keep2[i] = string.rep("x", 40) .. i end
        while true do task.wait() if #keep2 < 0 then break end end
        "#,
        40,
    );
    assert!(out.iter().all(|(l, _)| *l != Level::Error), "{out:?}");
    let snap = snapshot();
    let row = snap.scripts.iter().find(|s| s.path.ends_with("ProfHeap")).expect("row");
    assert!(row.heap_bytes > 500_000, "{row:?}");
    // The VM total is kept per kind of VM (one Server VM at a time in the
    // editor). Tests run Server VMs in parallel, and each poll overwrites
    // the total with its own, so it can't be compared with this script's.
    assert!(snap.vms.iter().any(|v| v.vm == VmKind::Server && v.heap_bytes > 0), "{:?}", snap.vms.iter().map(|v| (v.vm, v.heap_bytes)).collect::<Vec<_>>());
}

#[test]
fn native_directive() {
    assert!(source_is_native("--!strict\n--!native\nlocal x = 1"));
    assert!(source_is_native("-- header\n--!native"));
    assert!(!source_is_native("local x = 1\n--!native"));
    assert!(!source_is_native("--!strict"));
}

#[test]
fn native_functions_are_flagged() {
    start_recording(false);
    set_sample_hz(4000);
    let out = run(
        "ProfNative",
        r#"--!native
-- (vararg: --!native compiles at -O2, which would inline a small function)
local function crunch(n, ...)
    local x = 0
    for i = 1, n do x = x + (i % 7) * 0.5 end
    return x
end
-- Deferred --!native codegen drains at the start of the first Runtime::step.
task.wait()
local t0 = os.clock()
local n = 0
while os.clock() - t0 < 0.05 and n < 400 do crunch(100000) n += 1 end
print("NDONE")
"#,
        3,
    );
    assert!(out.iter().any(|(_, s)| s.contains("NDONE")), "{out:?}");
    let snap = snapshot();
    let row = snap.scripts.iter().find(|s| s.path.ends_with("ProfNative")).expect("row");
    assert!(row.native);
    let f = snap.functions.iter().find(|f| f.script.ends_with("ProfNative") && &*f.name == "crunch").unwrap_or_else(|| {
        panic!(
            "{:#?}\n{:#?}",
            snap.functions.iter().filter(|f| f.script.contains("ProfNative")).collect::<Vec<_>>(),
            snap.tree.iter().filter(|n| n.script.contains("ProfNative")).collect::<Vec<_>>()
        )
    });
    // Native code needs codegen support on this CPU (and no RUSTUDIO_NO_NATIVE).
    if std::env::var_os("RUSTUDIO_NO_NATIVE").is_none() {
        assert!(f.native, "{f:?}");
    }
}

#[test]
fn off_records_nothing_new() {
    // A script that never ran while profiling has no row.
    // (Tests run in parallel: only meaningful when nothing turned it on
    // before or during the run.)
    if on() {
        return;
    }
    run("ProfOff", "print(1)", 1);
    if on() {
        return;
    }
    assert!(!snapshot().scripts.iter().any(|s| s.path.ends_with("ProfOff")));
}

#[test]
fn exact_mode_counts_calls_and_times_functions() {
    let _exact = one_exact_test();
    set_exact(true);
    let out = run(
        "ProfExact",
        r#"--!optimize 1
local function leaf(i)
    return math.sqrt(i) + 1
end
local function mid(n)
    local x = 0
    for i = 1, n do x = x + leaf(i) end
    return x
end
local part = Instance.new("Part")
for _ = 1, 10 do
    mid(100)
    part:FindFirstChild("Nope")
end
local ok = pcall(function() mid(5) error("boom") end)
task.wait()
mid(7)
print("XDONE", ok)
"#,
        3,
    );
    assert!(out.iter().any(|(_, s)| s.contains("XDONE")), "{out:?}");
    let snap = snapshot();
    assert!(snap.exact);
    let f = |name: &str| {
        snap.functions
            .iter()
            .find(|f| f.script.ends_with("ProfExact") && &*f.name == name)
            .unwrap_or_else(|| panic!("no {name}: {:#?}", snap.functions.iter().filter(|f| f.calls > 0).take(20).collect::<Vec<_>>()))
            .clone()
    };
    let mid = f("mid");
    assert_eq!(mid.calls, 12, "{mid:?}");
    let leaf = f("leaf");
    assert_eq!(leaf.calls, 1012, "{leaf:?}");
    assert!(mid.exact_total_ms >= leaf.exact_total_ms, "{mid:?} {leaf:?}");
    assert!(mid.exact_self_ms > 0.0 && mid.max_ms > 0.0);
    // The engine method through __namecall, by name.
    let ffc = snap.functions.iter().find(|f| f.c && &*f.name == "FindFirstChild" && f.vm == VmKind::Server);
    assert!(ffc.is_some_and(|f| f.calls >= 10), "{:#?}", snap.functions.iter().filter(|f| f.c).collect::<Vec<_>>());
    // Tree: leaf under mid under the script root.
    let i = snap.exact_tree.iter().position(|n| n.script.ends_with("ProfExact") && &*n.name == "leaf").unwrap();
    let p = &snap.exact_tree[snap.exact_tree[i].parent.unwrap() as usize];
    assert_eq!(&*p.name, "mid");
    set_exact(false);
}

#[test]
fn resumes_and_markers_are_script_spans_on_the_timeline() {
    use rustudio_core::profiler as p;
    p::enable();
    let out = run(
        "ProfTimeline",
        r#"
        for _ = 1, 3 do
            debug.profilebegin("tl-mark")
            local x = 0
            for i = 1, 20000 do x = x + i end
            debug.profileend()
            task.wait()
        end
        print("TLDONE")
        "#,
        6,
    );
    p::frame(p::FrameKind::Render);
    let cap = p::snapshot();
    p::disable();
    assert!(out.iter().any(|(_, s)| s.contains("TLDONE")), "{out:?}");
    let name_of = |n: u32| cap.names.get(n as usize).map(String::as_str).unwrap_or("");
    let spans: Vec<_> = cap.tracks.iter().flat_map(|t| t.spans.iter()).collect();
    let script = spans
        .iter()
        .filter(|s| s.cat == p::Cat::Script && name_of(s.name) == "ServerScriptService.ProfTimeline")
        .count();
    assert!(script >= 4, "{script} script spans");
    let marks: Vec<_> = spans.iter().filter(|s| name_of(s.name) == "tl-mark").collect();
    assert_eq!(marks.len(), 3);
    assert!(marks.iter().all(|m| m.cat == p::Cat::Script && m.depth >= 1));
    // The capture carries the script profile.
    assert!(cap.extensions.contains_key("scripts"));
}

/// Exact mode is one switch for the process: the tests that use it take turns.
fn one_exact_test() -> std::sync::MutexGuard<'static, ()> {
    static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
    TURN.lock().unwrap_or_else(|e| e.into_inner())
}

/// A server whose VM has met more scripts than it has memory categories.
fn crowded_server() -> Runtime {
    let mut d = Document::new_place();
    let sss = d.find_child(d.dom.root_ref(), "ServerScriptService").unwrap();
    let kit = d.dom.insert(sss, InstanceBuilder::new("Folder").with_name("Kit"));
    for i in 0..300 {
        d.dom.insert(kit, InstanceBuilder::new("ModuleScript").with_property("Source", format!("return {i}")));
    }
    let rt = Runtime::new().unwrap();
    rt.enter(World::new(d, RunMode::Run));
    rt.bind_globals().unwrap();
    start_script(&rt, "First", "for _, m in script.Parent.Kit:GetChildren() do require(m) end");
    rt
}

fn add_script(rt: &Runtime, class: &str, name: &str, source: &str) -> rbx_dom_weak::types::Ref {
    let mut w = rt.lua.app_data_mut::<World>().unwrap();
    let d = w.doc.as_mut().unwrap();
    let sss = d.find_child(d.dom.root_ref(), "ServerScriptService").unwrap();
    d.dom.insert(sss, InstanceBuilder::new(class).with_name(name).with_property("Source", source.to_string()))
}

fn start_script(rt: &Runtime, name: &str, source: &str) {
    let s = add_script(rt, "Script", name, source);
    rt.run_script(s);
}

/// A session's frame: Heartbeat, and the waits that are over.
fn frame(rt: &Runtime) {
    let run_service = {
        let w = rt.lua.app_data_ref::<World>().unwrap();
        let d = w.doc.as_ref().unwrap();
        d.find_child(d.dom.root_ref(), "RunService").unwrap()
    };
    rt.fire(run_service, "Heartbeat", vec![mlua::Value::Number(1.0 / 60.0)]);
    rt.step(1.0 / 60.0);
}

/// Scripts `{prefix}00`, `{prefix}01`, … one after the other, each destroyed
/// and collected before the next starts. Each calls its own function
/// `{prefix}00_work` (on line 3 + its number) five times: as it starts, from a
/// Heartbeat handler, in a coroutine after a wait, in a spawned thread after
/// one, and after its own wait.
fn replaced_scripts(rt: &Runtime, prefix: &str) -> usize {
    const SCRIPTS: usize = 24;
    for i in 0..SCRIPTS {
        let (name, blank) = (format!("{prefix}{i:02}"), "\n".repeat(i));
        start_script(
            rt,
            &name,
            &format!(
                "--!optimize 1\n{blank}
local function {name}_work() return math.sqrt(2) end
{name}_work()
game:GetService('RunService').Heartbeat:Once(function() {name}_work() end)
coroutine.wrap(function() task.wait() {name}_work() end)()
task.spawn(function() task.wait() {name}_work() end)
task.wait() {name}_work() task.wait()
script:Destroy()"
            ),
        );
        for _ in 0..4 {
            frame(rt);
        }
        rt.lua.gc_collect().unwrap();
        rt.lua.gc_collect().unwrap();
    }
    SCRIPTS
}

/// However many scripts a VM runs, and whichever came and went before at the
/// same addresses, each function is under the script it was written in, at
/// its line, and each resumption under the script whose code it enters.
#[test]
fn work_is_named_by_its_own_script() {
    let _exact = one_exact_test();
    let _watchdog = Watchdog::arm("names");
    set_live(true);
    set_exact(true);
    let rt = crowded_server();
    let scripts = replaced_scripts(&rt, "ProfGone");
    // Two scripts of one name, and a module whose handler runs for a script
    // that does not have the function.
    start_script(&rt, "ProfTwin", "--!optimize 1\nlocal function twin_a() return math.sqrt(1) end\ntwin_a()");
    start_script(&rt, "ProfTwin", "--!optimize 1\n\n\nlocal function twin_b() return math.sqrt(1) end\ntwin_b()");
    add_script(
        &rt,
        "ModuleScript",
        "ProfShared",
        "--!optimize 1\nlocal function shared_work() return math.sqrt(1) end\n\
         return function(signal) signal:Once(function() shared_work() end) end",
    );
    start_script(&rt, "ProfUser", "require(script.Parent.ProfShared)(game:GetService('RunService').Heartbeat)");
    // Two of the same text, which share its chunk and so the chunk's name.
    for name in ["ProfCopyA", "ProfCopyB"] {
        start_script(&rt, name, "game:GetService('RunService').Heartbeat:Once(function() end)");
    }
    frame(&rt);
    // Coroutines at the addresses of another script's threads.
    let collect = rt.lua.create_function(|lua, ()| lua.gc_collect().and_then(|()| lua.gc_collect())).unwrap();
    rt.lua.globals().set("collect", collect).unwrap();
    start_script(&rt, "ProfLeft", "for _ = 1, 40 do task.spawn(function() end) end");
    start_script(&rt, "ProfNext", "collect() for _ = 1, 40 do coroutine.wrap(function() task.wait() end)() end");
    frame(&rt);
    set_exact(false);
    let out = rt.leave().output;
    assert!(out.iter().all(|(l, _)| *l != Level::Error), "{out:?}");

    let snap = snapshot();
    let function = |name: &str| {
        let found: Vec<_> = snap.functions.iter().filter(|f| &*f.name == name).map(|f| (&*f.script, f.line, f.calls)).collect();
        assert_eq!(found.len(), 1, "{name}: {found:?}");
        found[0]
    };
    let handlers = |path: &str| -> u64 {
        let rows = snap.scripts.iter().filter(|s| &*s.path == path);
        rows.flat_map(|s| &s.entries).filter(|e| e.kind == EntryKind::Event).map(|e| e.calls).sum()
    };
    let resumes = |name: &str| {
        let path = format!("ServerScriptService.{name}");
        snap.scripts.iter().filter(|s| *s.path == *path).map(|s| s.resumes).sum::<u64>()
    };
    for i in 0..scripts {
        let (path, name) = (format!("ServerScriptService.ProfGone{i:02}"), format!("ProfGone{i:02}_work"));
        assert_eq!(function(&name), (path.as_str(), 3 + i as u32, 5));
        let row = snap.scripts.iter().find(|s| *s.path == *path).unwrap_or_else(|| panic!("no row for {path}"));
        // (its start, the handler, the spawned function, and four waits)
        assert_eq!(row.resumes, 7, "{row:?}");
        assert_eq!(handlers(&path), 1, "{row:?}");
    }
    assert_eq!(function("twin_a"), ("ServerScriptService.ProfTwin", 2, 1));
    assert_eq!(function("twin_b"), ("ServerScriptService.ProfTwin", 4, 1));
    assert_eq!(function("shared_work"), ("ServerScriptService.ProfShared", 2, 1));
    assert_eq!(handlers("ServerScriptService.ProfShared"), 1);
    assert_eq!(handlers("ServerScriptService.ProfUser"), 0);
    assert_eq!([resumes("ProfCopyA"), resumes("ProfCopyB")], [2, 2]);
    assert_eq!([resumes("ProfLeft"), resumes("ProfNext")], [41, 41]);
}

/// The bench's list (and the hitch lines, which take their names from it)
/// counts nothing under a script that is gone.
#[test]
fn bench_labels_are_the_running_code() {
    let _watchdog = Watchdog::arm("bench labels");
    let rt = crowded_server();
    rustudio_core::bench::set_lua_profiling(true);
    let scripts = replaced_scripts(&rt, "BenchGone");
    start_script(&rt, "BenchGoneDefers", "task.defer(function() end)");
    frame(&rt);
    rustudio_core::bench::set_lua_profiling(false);
    let out = rt.leave().output;
    assert!(out.iter().all(|(l, _)| *l != Level::Error), "{out:?}");
    let mut seen: Vec<(String, u64)> =
        rustudio_core::bench::take_lua().into_iter().map(|(l, _, n)| (l, n)).filter(|(l, _)| l.contains("BenchGone")).collect();
    seen.sort();
    let mut want = Vec::new();
    for i in 0..scripts {
        let (path, line) = (format!("ServerScriptService.BenchGone{i:02}"), 3 + i);
        want.push((format!("(start) {path}"), 1));
        want.push((format!("{path}:{} Heartbeat", line + 2), 1));
        // (a thread has one label, where it first waited)
        for (waiting, waits) in [(line + 3, 1), (line + 4, 1), (line + 5, 2)] {
            want.push((format!("(resume) {path}:{waiting}"), waits));
        }
    }
    want.push(("(start) ServerScriptService.BenchGoneDefers".to_string(), 1));
    want.push(("(resume) ServerScriptService.BenchGoneDefers:1".to_string(), 1));
    want.sort();
    assert_eq!(seen, want);
}
