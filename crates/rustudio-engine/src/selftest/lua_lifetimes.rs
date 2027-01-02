//! How long the engine keeps what scripts hand it: a thread's task library
//! state ends with the thread, and the values Rust holds (they share one Lua
//! stack, which ends at a million) come back to the count before and don't
//! grow with what scripts connect, delay or insert.

use super::*;

fn edit_runtime() -> Runtime {
    let rt = Runtime::new().unwrap();
    rt.enter(World::new(Document::new_place(), RunMode::Edit));
    rt.bind_globals().unwrap();
    rt
}

fn exec(rt: &Runtime, src: &str) {
    rt.lua.load(src).set_name("=test").exec().unwrap();
    rt.dispatch();
}

fn frames(rt: &Runtime, n: usize) {
    for _ in 0..n {
        rt.edit_frame(1.0 / 60.0, true);
    }
}

fn errors(rt: &Runtime) -> Vec<String> {
    let mut w = world(&rt.lua).unwrap();
    std::mem::take(&mut w.output).into_iter().filter(|(l, _)| *l == Level::Error).map(|(_, s)| s).collect()
}

/// Makes 300 delayed threads with `make`, lets the delays come due and the
/// threads be collected, then has as many new threads take each task call.
fn new_threads_after(make: &str) {
    let rt = edit_runtime();
    exec(&rt, &format!("for i = 1, 300 do {make} end"));
    frames(&rt, 3);
    errors(&rt);
    rt.gc_collect();
    rt.gc_collect();
    exec(
        &rt,
        r#"
        _G.ran = 0
        local function run() _G.ran += 1 end
        for i = 1, 300 do
            task.defer(run)
            task.defer(run, i)
            task.delay(0, run)
            task.delay(0, run, i)
            task.spawn(run)
            task.spawn(coroutine.create(run))
            task.spawn(function() task.wait() run() end)
        end
        "#,
    );
    frames(&rt, 3);
    let failed = errors(&rt);
    assert!(failed.is_empty(), "{make}: {:?}", failed.first());
    assert_eq!(rt.lua.load("return _G.ran").eval::<usize>().unwrap(), 300 * 7, "{make}");
}

#[test]
fn a_new_thread_has_no_task_state_of_a_collected_one() {
    // Closed, returned, raised and cancelled while their delays wait.
    new_threads_after("coroutine.close(task.delay(0, function() end))");
    new_threads_after("local t = coroutine.create(function() end) task.delay(0, t) coroutine.resume(t)");
    new_threads_after("local t = coroutine.create(function() error('x') end) task.delay(0, t) coroutine.resume(t)");
    new_threads_after("task.cancel(task.delay(0, function() end))");
    // Run to the end by the delay itself.
    new_threads_after("task.delay(0, function() end)");
}

#[test]
fn a_delay_due_on_a_dead_thread_leaves_that_thread_delayed() {
    let rt = edit_runtime();
    exec(
        &rt,
        r#"
        _G.pending = task.delay(60, function() end)
        _G.dead = task.delay(0, function() end)
        coroutine.close(_G.dead)
        "#,
    );
    frames(&rt, 3);
    rt.gc_collect();
    exec(
        &rt,
        r#"
        for _, t in {_G.pending, _G.dead} do
            for _, name in {"defer", "spawn"} do
                local ok, err = pcall(task[name], t)
                assert(not ok and string.find(err, "Cannot call task." .. name .. " on a thread that is already 'delayed' in the task library", 1, true), tostring(err))
            end
        end
        -- A thread the dead one's holder makes is its own.
        task.defer(coroutine.create(function() end))
        task.cancel(_G.dead)
        task.defer(_G.dead)
        "#,
    );
}

const N: usize = 500;

/// A Folder of `N` Folders under a parent of its own, and a listener on
/// Workspace.DescendantAdded that calls `_G.each(instance)`.
const LISTEN: &str = r#"
    _G.make = function()
        local root = Instance.new("Folder")
        for i = 1, 500 do
            local f = Instance.new("Folder")
            f.Name = "F" .. i
            f.Parent = root
        end
        return root
    end
    _G.got = 0
    workspace.DescendantAdded:Connect(function(i)
        _G.got += 1
        if _G.each then _G.each(i) end
    end)
    -- (once through: the handler's kept thread, the first errors' pools)
    _G.make().Parent = workspace
    workspace:FindFirstChildOfClass("Folder"):Destroy()
"#;

#[test]
fn adding_and_removing_instances_gives_every_reference_back() {
    let rt = edit_runtime();
    exec(&rt, LISTEN);
    frames(&rt, 3);
    let before = live_refs(&rt.lua);
    // What listeners do with an instance: wait for a child that never comes,
    // connect to it, wait on it, defer and delay with it.
    exec(
        &rt,
        r#"
        _G.timeouts = 0
        _G.each = function(i)
            i.Changed:Connect(function() end)
            i:GetPropertyChangedSignal("Name"):Connect(function() end)
            task.spawn(function() i.AncestryChanged:Wait() end)
            task.defer(function(x) assert(x == i) end, i)
            task.delay(0.02, function(x) assert(x == i) end, i)
            if i:WaitForChild("Never", 0.05) == nil then _G.timeouts += 1 end
        end
        "#,
    );
    for _ in 0..4 {
        exec(&rt, "local m = _G.make() m.Parent = workspace _G.model = m");
        frames(&rt, 6);
        exec(&rt, "_G.model:Destroy() _G.model = nil");
        frames(&rt, 3);
    }
    assert_eq!(errors(&rt), Vec::<String>::new());
    assert_eq!(rt.lua.load("return _G.timeouts").eval::<usize>().unwrap(), 4 * (N + 1), "the waits ended");
    let after = live_refs(&rt.lua);
    assert!(after <= before + 10, "{before} references before, {after} after");
}

#[test]
fn references_do_not_grow_with_what_scripts_connect_and_schedule() {
    let rt = edit_runtime();
    exec(&rt, LISTEN);
    exec(
        &rt,
        r#"
        _G.model = _G.make()
        _G.log = {}
        local function count(k) _G.log[k] = (_G.log[k] or 0) + 1 end
        _G.each = function(i)
            i:GetPropertyChangedSignal("Name"):Connect(function() count("changed") end)
            task.spawn(function() i:GetPropertyChangedSignal("Name"):Wait() count("waited") end)
            task.defer(function(x, n) assert(x == i and n == 7) count("deferred") end, i, 7)
            task.delay(0.1, function(x, t) assert(x == i and t[1] == i) count("delayed") end, i, {i})
            task.spawn(function() count(i:WaitForChild("Late").Parent == i and "child" or "wrong") end)
        end
        "#,
    );
    let before = live_refs(&rt.lua);
    // (not dispatched yet: the deferred threads are still queued)
    rt.lua.load("_G.model.Parent = workspace").exec().unwrap();
    let held = live_refs(&rt.lua);
    assert!(held <= before + 20, "{before} references before, {held} with {N} instances listened to");
    // The kept values are what they were, through a collection.
    rt.gc_collect();
    frames(&rt, 2);
    exec(
        &rt,
        r#"
        _G.each = nil
        for _, i in _G.model:GetChildren() do
            i.Name = "Renamed"
            local c = Instance.new("Folder")
            c.Name = "Late"
            c.Parent = i
        end
        "#,
    );
    frames(&rt, 10);
    assert_eq!(errors(&rt), Vec::<String>::new());
    let log: std::collections::BTreeMap<String, usize> = rt.lua.load("return _G.log").eval().unwrap();
    for (what, n) in [("changed", N), ("waited", N), ("child", N)] {
        assert_eq!(log.get(what), Some(&n), "{log:?}");
    }
    // (the model itself too)
    assert!(log["deferred"] == N + 1 && log["delayed"] == N + 1 && !log.contains_key("wrong"), "{log:?}");
}

/// A model's fires are queued together; its values are not.
#[test]
fn a_large_insert_holds_one_value_at_a_time() {
    for mode in [signal_timing::SignalMode::Immediate, signal_timing::SignalMode::Deferred] {
        let rt = edit_runtime();
        exec(&rt, LISTEN);
        frames(&rt, 1);
        world(&rt.lua).unwrap().signal_mode = mode;
        let peak = std::rc::Rc::new(std::cell::Cell::new(0));
        let seen = peak.clone();
        let probe = rt
            .lua
            .create_function(move |lua, ()| {
                seen.set(seen.get().max(live_refs(lua)));
                Ok(())
            })
            .unwrap();
        rt.lua.globals().raw_set("__rs_probe", probe).unwrap();
        exec(&rt, "local probe = __rs_probe _G.got = 0 _G.each = function() probe() end");
        let before = live_refs(&rt.lua);
        for step in ["_G.m = _G.make() _G.m.Parent = workspace", "workspace.DescendantRemoving:Connect(_G.each)", "_G.m:Destroy()"] {
            exec(&rt, step);
        }
        assert_eq!(rt.lua.load("return _G.got").eval::<usize>().unwrap(), N + 1);
        assert!(peak.get() <= before + 20, "{mode:?}: {before} references before, {} in a handler", peak.get());
    }
}

#[test]
fn an_instance_of_a_queued_fire_is_there_for_its_handler() {
    let rt = edit_runtime();
    world(&rt.lua).unwrap().signal_mode = signal_timing::SignalMode::Deferred;
    exec(
        &rt,
        r#"
        _G.names = {}
        workspace.DescendantRemoving:Connect(function(i) table.insert(_G.names, i.ClassName .. " " .. i.Name) end)
        "#,
    );
    rt.lua
        .load("local f = Instance.new('Folder') f.Name = 'Gone' f.Parent = workspace f:Destroy()")
        .exec()
        .unwrap();
    // The fire is still queued: nothing but it needs the instance.
    rt.gc_collect();
    rt.gc_collect();
    rt.collect(&|_| false, 10_000);
    rt.dispatch();
    let names: Vec<String> = rt.lua.load("return _G.names").eval().unwrap();
    assert_eq!(names, ["Folder Gone"]);
}

#[test]
fn a_destroyed_bindable_keeps_no_callback() {
    let rt = edit_runtime();
    let calls = r#"
        for i = 1, 200 do
            local b = Instance.new("BindableFunction")
            b.OnInvoke = function(x) if x == 2 then b:Destroy() end return x end
            assert(b:Invoke(1) == 1)
            if i % 2 == 0 then b:Destroy() else assert(b:Invoke(2) == 2) end
        end
    "#;
    exec(&rt, calls);
    frames(&rt, 3);
    let before = live_refs(&rt.lua);
    exec(&rt, calls);
    frames(&rt, 3);
    let after = live_refs(&rt.lua);
    assert!(after <= before + 10, "{before} references before, {after} after");
}
