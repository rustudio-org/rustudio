//! What CollectionService collections cost in a place of 90,000 instances:
//! making one, a frame in which nothing changes, and instances that arrive,
//! move, are written, get tags and are destroyed while many are live.
//!
//! ```sh
//! cargo test --release -p rustudio-engine --lib collections_bench -- --ignored --nocapture
//! ```
//!
//! RUSTUDIO_COLLECTIONS_LIVE=N sets how many stay live (default 20).

use crate::globals_parity::harness_env;
use crate::runtime::{RunMode, Runtime, World};
use mlua::{Function, Table, Value};
use rbx_dom_weak::{types::{Enum, Variant}, ustr};
use rustudio_core::doc::Document;
use rustudio_core::time::Instant;

const SRC: &str = r##"
local live = ...
local CS = game:GetService("CollectionService")
local map = Instance.new("Folder")
map.Name = "Map"
local models = {}
local function model(i, parent)
    local m = Instance.new("Model")
    m.Name = "Model" .. i
    for j = 1, 89 do
        local p = Instance.new(if j % 9 == 0 then "MeshPart" else "Part")
        p.Name = if j == 1 then "Handle" else "P" .. j
        p.Anchored = true
        p.Parent = m
        if j % 10 == 0 then Instance.new("Decal").Parent = p end
    end
    local s = Instance.new(if i % 100 == 0 then "SpawnLocation" else "Folder")
    s.Name = "Extra"
    s.Parent = m
    m.Parent = parent
    return m
end
for i = 1, 909 do
    models[i] = model(i, map)
    if i % 10 == 0 then models[i]:AddTag("Car") end
    if i % 10 == 0 then models[i].Handle:AddTag("Coin") end
end
map.Parent = workspace
local M = { handles = {}, heard = 0 }
function M.hold(q) CS:CreateCollection(q).OnAdded = function() M.heard += 1 end end
function M.query(q) workspace:QueryDescendants(q) end
function M.query_model(q) models[500]:QueryDescendants(q) end
M.create_then_destroy = function(q) CS:CreateCollection(q):Destroy() end
local kinds = { ".Tag%d", "#Name%d", "SpawnLocation.Tag%d", "Model#Name%d", "Camera.Tag%d", ".Car.Tag%d", "Seat#Name%d",
    ".Coin", "SpawnLocation", "Seat" }
function M.fill()
    for i = 1, live do
        local h = CS:CreateCollection(string.format(kinds[(i - 1) % #kinds + 1], i))
        h.OnAdded = function() M.heard += 1 end
        h.OnRemoved = function() M.heard += 1 end
        h.OnChanged = function() M.heard += 1 end
        M.handles[i] = h
    end
end
local spare, loose = {}, {}
function M.prepare()
    for i = 1, 50 do
        spare[i] = Instance.new("Model")
        spare[i].Name = "New" .. i
        for j = 1, 99 do
            local p = Instance.new("Part")
            p.Anchored = true
            p.Parent = spare[i]
            loose[#loose + 1] = p
        end
    end
end
function M.arrive() for _, m in spare do m.Parent = workspace end end
function M.move() for _, p in loose do p.Parent = map end end
function M.write() for _, p in loose do p.Transparency = 0.5 end end
function M.tag() for _, p in loose do p:AddTag("Coin") end end
function M.untag() for _, p in loose do p:RemoveTag("Coin") end end
function M.destroy() for i = 1, 10 do loose[i]:Destroy() end end
return M
"##;

#[test]
#[ignore = "benchmark"]
fn collections_bench() {
    let live: u32 = std::env::var("RUSTUDIO_COLLECTIONS_LIVE").ok().and_then(|v| v.parse().ok()).unwrap_or(20);
    let mut d = Document::new_place();
    let ws = d.find_child(d.dom.root_ref(), "Workspace").unwrap();
    d.dom.get_by_ref_mut(ws).unwrap().properties.insert(ustr("SignalBehavior2"), Variant::Enum(Enum::from_u32(2)));
    let rt = Runtime::new().unwrap();
    rt.enter(World::new(d, RunMode::Run));
    rt.bind_globals().unwrap();
    rt.world_mut().unwrap().script_timeout = Some(0.0);
    let env = harness_env(&rt.lua).unwrap();
    env.raw_set("script", Value::Nil).unwrap();
    let m: Table = rt.lua.load(SRC).set_name("=bench").set_environment(env).call(live).unwrap();
    let ms = |f: &dyn Fn()| {
        let t = Instant::now();
        f();
        t.elapsed().as_secs_f64() * 1000.0
    };
    let call = |name: &str| m.get::<Function>(name).unwrap().call::<()>(()).unwrap();
    let step = || rt.step(1.0 / 60.0);
    for _ in 0..5 {
        step();
    }
    println!("instances {}", rt.world_mut().unwrap().d().dom.descendants().count());
    let create: Function = m.get("create_then_destroy").unwrap();
    println!("first create {:>27} {:9.3} ms", "Camera", ms(&|| create.call::<()>("Camera").unwrap()));
    for q in [
        ".Coin", ".Nothing", "SpawnLocation", "Camera", "Part", "#Handle", "#Extra", "Part.Coin", "Model#Model7", "Model.Car, Seat",
        "Model > #Handle.Coin", "Part[Transparency>0.5]", "[$Health>5]", ":not(Part)",
    ] {
        let mut t: Vec<f64> = (0..5).map(|_| ms(&|| create.call::<()>(q).unwrap())).collect();
        t.sort_by(f64::total_cmp);
        println!("create {q:>33} {:9.3} ms", t[2]);
        step();
    }
    for (on, name) in [("workspace", "query"), ("a model", "query_model")] {
        let query: Function = m.get(name).unwrap();
        for q in ["Part", "SpawnLocation", "#Handle", "[$Health>5]", "Part[Transparency>0.5]"] {
            let mut t: Vec<f64> = (0..5).map(|_| ms(&|| query.call::<()>(q).unwrap())).collect();
            t.sort_by(f64::total_cmp);
            println!("QueryDescendants, {on:>9} {q:>22} {:9.3} ms", t[2]);
        }
    }
    let idle = |what: &str| {
        let mut t: Vec<f64> = (0..5).map(|_| ms(&step)).collect();
        t.sort_by(f64::total_cmp);
        println!("idle frame, {what:>36} {:9.3} ms", t[2]);
    };
    idle("no collection");
    call("fill");
    step();
    idle(&format!("{live} live"));
    call("prepare");
    step();
    for (op, n) in [("arrive", 5000), ("write", 4950), ("tag", 4950), ("untag", 4950), ("move", 4950), ("destroy", 10)] {
        let t = ms(&|| call(op));
        let s = ms(&step);
        println!("{op:>8} {n:>5}: calls {t:9.3} ms, frame {s:9.3} ms, {:9.3} us each", (t + s) * 1000.0 / n as f64);
        step();
    }
    let hold: Function = m.get("hold").unwrap();
    for q in ["Part[Transparency>0.7]", "Model:has(Seat)", "Part[LocalTransparencyModifier>0.7]"] {
        hold.call::<()>(q).unwrap();
        step();
        step();
        idle(&format!("and {q}"));
    }
    println!("heard {}", m.get::<u32>("heard").unwrap());
}
