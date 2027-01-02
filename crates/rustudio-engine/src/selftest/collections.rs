//! CollectionService's collections beside a plain version of them: random
//! trees, selectors, edits and callbacks, and the same told in the same
//! order by both. The plain one (collections_plain.luau, and the queries
//! below) offers every change to every collection, and works each out from
//! its whole tree once a frame and whenever an instance is destroyed.

use super::*;
use crate::runtime::{RunMode, Runtime};
use rbx_dom_weak::{ustr, InstanceBuilder};

fn collect_candidates(lua: &Lua, root: Ref, sels: &[Complex]) -> mlua::Result<Vec<Ref>> {
    // 1. Direct-child-only fast path: every selector is a single `>` step.
    let all_direct_child = !sels.is_empty()
        && sels
            .iter()
            .all(|steps| steps.len() == 1 && steps[0].comb == Comb::Child);
    if all_direct_child {
        let w = world(lua)?;
        let d = w.d();
        let skip_hidden = root == d.dom.root_ref() && crate::runtime::security::hides_core_services(lua);
        let mut out = Vec::new();
        if let Some(i) = d.dom.get_by_ref(root) {
            for &c in i.children() {
                if skip_hidden
                    && d.dom
                        .get_by_ref(c)
                        .is_some_and(|ci| crate::runtime::security::is_hidden_service_class(&ci.class))
                {
                    continue;
                }
                out.push(c);
            }
        }
        return Ok(out);
    }

    // 2. TagCache fast path: every complex selector has a `.Tag` on its final step
    //    AND `root` is inside the DataModel (which TagCache tracks incrementally).
    let in_dm = {
        let w = world(lua)?;
        let d = w.d();
        let dm = d.dom.root_ref();
        root == dm || d.is_ancestor(dm, root)
    };
    let all_tagged = in_dm && !sels.is_empty() && sels.iter().all(|s| !trailing_tags(s).is_empty());
    if all_tagged {
        let mut out = Vec::new();
        let mut seen: Option<FxHashSet<Ref>> = (sels.len() > 1).then(FxHashSet::default);
        let skip_hidden = {
            let w = world(lua)?;
            root == w.d().dom.root_ref() && crate::runtime::security::hides_core_services(lua)
        };
        for steps in sels {
            let tags = trailing_tags(steps);
            let mut best: Option<Vec<Ref>> = None;
            for t in tags {
                let refs = crate::runtime::ext::tagged(lua, t)?;
                if best.as_ref().is_none_or(|b| refs.len() < b.len()) {
                    best = Some(refs);
                    if best.as_ref().is_some_and(Vec::is_empty) {
                        break;
                    }
                }
            }
            let Some(refs) = best else { continue };
            let w = world(lua)?;
            let d = w.d();
            let dm = d.dom.root_ref();
            for r in refs {
                if r == root || !d.is_ancestor(root, r) {
                    continue;
                }
                if skip_hidden {
                    let mut cur = r;
                    let mut hidden = false;
                    while let Some(ci) = d.dom.get_by_ref(cur) {
                        if ci.parent() == dm {
                            hidden = crate::runtime::security::is_hidden_service_class(&ci.class);
                            break;
                        }
                        if ci.parent().is_none() {
                            break;
                        }
                        cur = ci.parent();
                    }
                    if hidden {
                        continue;
                    }
                }
                if let Some(s) = seen.as_mut() {
                    if !s.insert(r) {
                        continue;
                    }
                }
                out.push(r);
            }
        }
        return Ok(out);
    }

    // 3. General fast path: native pre-order DFS over WeakDom Refs (zero Lua allocations).
    let w = world(lua)?;
    let d = w.d();
    let skip_hidden = root == d.dom.root_ref() && crate::runtime::security::hides_core_services(lua);
    let mut stack = Vec::with_capacity(64);
    let mut out = Vec::new();
    if let Some(i) = d.dom.get_by_ref(root) {
        for &c in i.children().iter().rev() {
            if skip_hidden
                && d.dom
                    .get_by_ref(c)
                    .is_some_and(|ci| crate::runtime::security::is_hidden_service_class(&ci.class))
            {
                continue;
            }
            stack.push(c);
        }
    }
    while let Some(r) = stack.pop() {
        out.push(r);
        if let Some(i) = d.dom.get_by_ref(r) {
            for &c in i.children().iter().rev() {
                stack.push(c);
            }
        }
    }
    Ok(out)
}

/// `tree_order`: the matches in the order a walk of `root`'s tree meets
/// them (a tag's own list keeps no such order).
fn eval_selector_str(lua: &Lua, root: Ref, raw: &[u8], tree_order: bool) -> mlua::Result<Table> {
    if raw.iter().all(|b| b.is_ascii_whitespace()) {
        return lua.create_table();
    }
    let sels = Parser::new(raw).parse().map_err(rt_err)?;
    let cands = collect_candidates(lua, root, &sels)?;
    let k_tags = rbx_dom_weak::ustr("Tags");
    let k_attrs = rbx_dom_weak::ustr("Attributes");
    let mut matched = Vec::new();
    if !has_lua(&sels) {
        let w = world(lua)?;
        let d = w.d();
        for r in cands {
            if match_any_doc(d, r, &sels, root, k_tags, k_attrs)? {
                matched.push(r);
            }
        }
    } else {
        let mut ctx = EvalCtx::new(lua, root);
        for r in cands {
            if match_any(&mut ctx, r, &sels, root)? {
                matched.push(r);
            }
        }
    }
    if tree_order && matched.len() > 1 {
        matched = in_tree_order(lua, root, matched)?;
    }
    list(lua, matched)
}

/// `refs` (all under `root`) in pre-order of `root`'s tree.
fn in_tree_order(lua: &Lua, root: Ref, refs: Vec<Ref>) -> mlua::Result<Vec<Ref>> {
    let mut want: FxHashSet<Ref> = refs.into_iter().collect();
    let mut out = Vec::with_capacity(want.len());
    let w = world(lua)?;
    let d = w.d();
    let mut stack: Vec<Ref> = d.dom.get_by_ref(root).map(|i| i.children().iter().rev().copied().collect()).unwrap_or_default();
    while let Some(r) = stack.pop() {
        if want.remove(&r) {
            out.push(r);
            if want.is_empty() {
                break;
            }
        }
        if let Some(i) = d.dom.get_by_ref(r) {
            stack.extend(i.children().iter().rev().copied());
        }
    }
    Ok(out)
}

fn matches_one_str(lua: &Lua, root: Ref, raw: &[u8], target: Ref) -> mlua::Result<bool> {
    if raw.iter().all(|b| b.is_ascii_whitespace()) || target == root {
        return Ok(false);
    }
    {
        let w = world(lua)?;
        let d = w.d();
        if !d.exists(target) || !d.is_ancestor(root, target) {
            return Ok(false);
        }
    }
    let sels = Parser::new(raw).parse().map_err(rt_err)?;
    let k_tags = rbx_dom_weak::ustr("Tags");
    let k_attrs = rbx_dom_weak::ustr("Attributes");
    if !has_lua(&sels) {
        let w = world(lua)?;
        let d = w.d();
        match_any_doc(d, target, &sels, root, k_tags, k_attrs)
    } else {
        let mut ctx = EvalCtx::new(lua, root);
        match_any(&mut ctx, target, &sels, root)
    }
}

fn has_lua(sels: &[Complex]) -> bool {
    any_filter(sels, &|f| matches!(f, Filter::Prop { .. } | Filter::Radius { .. }))
}

/// Has `lua` use the plain version.
fn use_plain(lua: &Lua) -> mlua::Result<()> {
    use super::super::collections::CollectionEvent;
    let rs = lua.create_table()?;
    rs.set(
        "typed_object",
        lua.create_function(|lua, mt: Table| unsafe {
            lua.exec_raw::<Value>(mt, |l| {
                mlua::ffi::lua_newuserdata(l, 0);
                mlua::ffi::lua_insert(l, 1);
                mlua::ffi::lua_setmetatable(l, 1);
            })
        })?,
    )?;
    rs.set(
        "cast_str",
        lua.create_function(|lua, (v, i): (Value, usize)| crate::runtime::ext::cast_string_param(lua, &v, i, true))?,
    )?;
    rs.set(
        "query_validate",
        lua.create_function(|_, q: mlua::LuaString| {
            Ok(match Query::parse(&q.as_bytes()) {
                Ok(_) => (true, None),
                Err(e) => (false, Some(e)),
            })
        })?,
    )?;
    rs.set(
        "query_eval",
        lua.create_function(|lua, (root, q, first): (Value, mlua::LuaString, Option<bool>)| {
            eval_selector_str(lua, opt_inst(&root).unwrap(), &q.as_bytes(), first.unwrap_or(false))
        })?,
    )?;
    rs.set(
        "query_matches",
        lua.create_function(|lua, (root, q, i): (Value, mlua::LuaString, Value)| {
            matches_one_str(lua, opt_inst(&root).unwrap(), &q.as_bytes(), opt_inst(&i).unwrap())
        })?,
    )?;
    rs.set(
        "is_destroyed",
        lua.create_function(|lua, v: Value| {
            let r = opt_inst(&v).unwrap();
            let w = world(lua)?;
            Ok(w.destroyed.contains(&r) || !w.d().exists(r))
        })?,
    )?;
    rs.set(
        "mark_collections",
        lua.create_function(|lua, on: bool| {
            super::super::state(lua)?.has_collections = on;
            Ok(())
        })?,
    )?;
    rs.set(
        "col_defer",
        lua.create_function(|lua, (kind, id): (Value, Value)| {
            let mut w = world(lua)?;
            let (seq, depth) = (w.conn_seq(), w.defer_depth);
            let event = CollectionEvent::Plain(vec![kind, id]);
            w.events.push((Ref::none(), ustr("\0col"), event.into(), seq, depth));
            Ok(())
        })?,
    )?;
    let plain: Table = lua.load(include_str!("collections_plain.luau")).set_name("=rustudio.services").call(rs)?;
    let used: Table = lua.named_registry_value("svc_impl")?;
    for (name, of) in [
        ("CreateCollection", "CreateCollection"),
        ("GetCollections", "GetCollections"),
        ("plain_hook", "collections_hook"),
        ("plain_step", "collections_step"),
    ] {
        used.set(name, plain.get::<Value>(of)?)?;
    }
    Ok(())
}

const SCRIPT: &str = r##"
local rng = Random.new(SEED)
-- (an attribute some selectors fail on: what comes after them isn't told)
local BAD = SEED % 4 == 1
local CS = game:GetService("CollectionService")
local function pick(t) return if #t > 0 then t[rng:NextInteger(1, #t)] else nil end
local CLASSES = { "Part", "Part", "MeshPart", "Folder", "Model", "Seat", "IntValue", "StringValue", "Frame", "SpawnLocation",
    "TextLabel", "ScreenGui" }
local NAMES = { "A", "B", "C", "Handle" }
local TAGS = { "T", "U", "V" }
local SELECTORS = {
    ".T", ".U", ".T.U", "Part", "BasePart", "#A", "#Handle", "Part#A", "Part.T", "#B.U", "BasePart.T#A", ".T, .U", "Part, #B",
    "Model, Folder.T", "Folder > Part", "Model >> .T", "#A >> #B", ".T > .U", "> Part", "> .T", "> #A, > .U", "Folder.T > #A, Seat",
    ":not(Part)", "Part:not(.T)", "BasePart:not(#A, .U)", ".T:not(Model > Part)", "[$n]", "[$n=1]", "Part[$n>1]", "[$n>1].T", ".U[$n<=2]",
    "Model[$n] > Part", "[ClassName=Part]", "Part[Transparency>0.4]", "[Anchored=true]", "BasePart[Anchored=true].T", "IntValue[Value>=2]",
    "[Value=2]", "Model:has(.T)", ":has(> #A)", "Folder:not(:has(Part))", "Part:in-radius(10, .T)", "[Name=A]", "  ", "Camera", "#Nobody",
    ".Nobody", "Instance", "Folder.T >> Part.U", "[Transparency=0.5]", "Part[Anchored=true], #C", "[Anchored=true] > Part",
    ":not([Anchored=true])", "GuiObject[Visible=true]", "Folder >> [ClassName=Part].T", "Folder, .T",
    "[Name = \"A\"]", "Folder > [Name = \"B\"], Part[Name = \"C\"]", "TextLabel[Text = \"one\"], Seat", "[Name>A]",
    "TextLabel[Name = \"A\"][Text = \"two\"]", "Model >> [Text = \"one\"]", "ScreenGui[DisplayOrder = 2]",
    "ScreenGui[DisplayOrder = 1], #B", "Folder:not(#A) > Part", "Model[Name = \"A\"]:has(> Part)",
}
local log = {}
local function result(...)
    local _, v = pcall(...)
    return (string.split(tostring(v), "\n"))[1]
end
local function say(...) table.insert(log, table.concat({ ... }, " ")) end
local all, id = {}, {}
local function known(i)
    if id[i] == nil then
        table.insert(all, i)
        id[i] = "i" .. #all
        -- (one that arrived: which of them it is)
        local path, at = "", i
        while at.Parent do
            path = "." .. table.find(at.Parent:GetChildren(), at) .. path
            at = at.Parent
        end
        return id[i] .. path
    end
    return id[i]
end
local outside = Instance.new("Folder")
local spots = { workspace, Instance.new("Folder", workspace), Instance.new("Model", workspace), game:GetService("ReplicatedStorage"), outside }
for _, s in spots do known(s) end
local ROOTS = { workspace, workspace, spots[2], spots[3], spots[4], outside, game }
local handles, made = {}, 0
local act

local function create()
    if #handles >= 14 then return end
    local sel, root = pick(SELECTORS), pick(ROOTS)
    if rng:NextInteger(1, 6) == 1 then root = pick(all) end
    made += 1
    local n = "c" .. made
    local ok, h = pcall(CS.CreateCollection, CS, sel, root)
    say("create", n, sel, known(root), if ok then "ok" else string.split(tostring(h), "\n")[1])
    if not ok then return end
    table.insert(handles, { h = h, n = n })
    local busy = rng:NextInteger(1, 4) == 1
    local function on(what)
        return function(i, ...)
            say(n, what, known(i), select("#", ...), tostring((...)))
            if busy and rng:NextInteger(1, 5) == 1 then act() end
        end
    end
    local late = rng:NextInteger(1, 8) == 1
    if rng:NextInteger(1, 8) > 1 then h.OnAdded = on("added") end
    if late then task.wait() end
    if rng:NextInteger(1, 8) > 1 then pcall(function() h.OnRemoved = on("removed") end) end
    if rng:NextInteger(1, 3) > 1 then pcall(function() h.OnChanged = on("changed") end) end
end

local function make(parent)
    local i = Instance.new(pick(CLASSES))
    known(i)
    i.Name = pick(NAMES)
    if rng:NextInteger(1, 3) == 1 then i:AddTag(pick(TAGS)) end
    if rng:NextInteger(1, 4) == 1 then i:SetAttribute("n", rng:NextInteger(1, 3)) end
    if i:IsA("BasePart") then i.Position = Vector3.new(rng:NextInteger(0, 30), 0, 0) end
    i.Parent = parent
    return i
end

local depth = 0
function act()
    if depth > 3 then return end
    depth += 1
    local what = rng:NextInteger(1, 30)
    local i = pick(all)
    if what <= 5 then
        make(pick(all))
    elseif what <= 7 then
        local m = make(nil)
        for _ = 1, 4 do make(if rng:NextInteger(1, 2) == 1 then m else pick(m:GetDescendants()) or m) end
        pcall(function() m.Parent = pick(spots) end)
    elseif what <= 11 then
        local to = if rng:NextInteger(1, 5) == 1 then nil elseif rng:NextInteger(1, 2) == 1 then pick(spots) else pick(all)
        pcall(function() i.Parent = to end)
    elseif what <= 13 then
        pcall(function() i.Name = pick(NAMES) end)
    elseif what <= 16 then
        i:AddTag(pick(TAGS))
    elseif what <= 18 then
        i:RemoveTag(pick(TAGS))
    elseif what <= 20 then
        local v = rng:NextInteger(0, 5)
        i:SetAttribute("n", if v == 0 then nil elseif v == 5 and BAD then "x" else v)
    elseif what <= 23 then
        pcall(function() (i :: any).Transparency = rng:NextInteger(0, 2) / 2 end)
        pcall(function() (i :: any).Anchored = rng:NextInteger(0, 1) == 1 end)
        pcall(function() (i :: any).Value = rng:NextInteger(0, 3) end)
        pcall(function() (i :: any).Text = pick({ "one", "two", "three" }) end)
        pcall(function() (i :: any).DisplayOrder = rng:NextInteger(0, 2) end)
    elseif what == 24 then
        if not table.find(spots, i) or rng:NextInteger(1, 10) == 1 then pcall(i.Destroy, i) end
    elseif what == 25 then
        local ok, c = pcall(i.Clone, i)
        if ok and c and #c:GetDescendants() < 12 then
            known(c)
            for _, d in c:GetDescendants() do known(d) end
            pcall(function() c.Parent = pick(spots) end)
        end
    elseif what == 26 then
        create()
    elseif what == 27 and #handles > 5 then
        local e = table.remove(handles, rng:NextInteger(1, #handles))
        say("destroy", e.n, tostring(pcall(e.h.Destroy)), result(e.h.Destroy, e.h))
    elseif what == 28 and #handles > 0 then
        local e = pick(handles)
        say("count", e.n, result(e.h.GetCount, e.h), result(function() return e.h.Query end))
    elseif what == 29 then
        local ok, list = pcall(CS.GetCollections, CS, i)
        local names = {}
        for _, h in if ok then list else {} do
            for _, e in handles do if e.h == h then table.insert(names, e.n) end end
        end
        say("in", known(i), if ok then table.concat(names, ",") else string.split(tostring(list), "\n")[1])
    else
        task.defer(act)
    end
    depth -= 1
end

for _ = 1, 40 do make(pick(all)) end
for _ = 1, 6 do task.spawn(create) end
for frame = 1, 40 do
    for _ = 1, rng:NextInteger(0, 10) do act() end
    say("frame", frame)
    task.wait()
end
for _, e in handles do say("end", e.n, result(e.h.GetCount, e.h)) end
print("LOG\n" .. table.concat(log, "\n"))
"##;

/// A change that comes from outside the scripts, as a server's does: no
/// event is queued for it, the document's journal alone tells.
fn arrive(rt: &Runtime, n: &mut u64) {
    // (a small generator: the same changes in both runs)
    let mut roll = |below: usize| {
        *n = n.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((*n >> 33) as usize) % below
    };
    let mut w = rt.world_mut().unwrap();
    let ws = w.d().find_child(w.d().dom.root_ref(), "Workspace").unwrap();
    let all: Vec<Ref> = w.d().dom.descendants_of(ws).skip(1).map(|i| i.referent()).collect();
    for _ in 0..roll(4) {
        let r = all[roll(all.len())];
        let d = w.dm();
        match roll(6) {
            0 => {
                let b = InstanceBuilder::new(["Part", "Folder", "Model"][roll(3)])
                    .with_name(["A", "B", "Arrived"][roll(3)])
                    .with_child(InstanceBuilder::new("Part").with_name("A").with_property("Tags", Tags::from(vec!["T".to_string()])))
                    .with_child(InstanceBuilder::new("Seat").with_name("B"));
                let new = d.dom.insert(r, b);
                d.mark_tree(new);
            }
            1 => {
                d.dom.get_by_ref_mut(r).unwrap().name = ["A", "B", "C"][roll(3)].to_string();
                d.mark_prop(r, ustr("Name"));
            }
            2 => {
                let tags = [vec![], vec!["T".to_string()], vec!["U".to_string(), "T".to_string()]][roll(3)].clone();
                d.dom.get_by_ref_mut(r).unwrap().properties.insert(ustr("Tags"), Variant::Tags(Tags::from(tags)));
                d.mark_prop(r, ustr("Tags"));
            }
            3 => {
                let mut a = rbx_dom_weak::types::Attributes::new();
                a.insert("n".to_string(), Variant::Float64(roll(4) as f64));
                d.dom.get_by_ref_mut(r).unwrap().properties.insert(ustr("Attributes"), Variant::Attributes(a));
                d.mark_prop(r, ustr("Attributes"));
            }
            4 => {
                if d.class_of(r).is_some_and(|c| c == "TextLabel") {
                    let text = ["one", "two"][roll(2)].to_string();
                    d.set_prop_live(r, ustr("Text"), Variant::String(text));
                } else if d.class_of(r).is_some_and(|c| c == "Part") {
                    let (key, v) = [
                        ("Transparency", Variant::Float32(0.5)),
                        ("Anchored", Variant::Bool(true)),
                        ("Anchored", Variant::Bool(false)),
                    ][roll(3)]
                    .clone();
                    d.dom.get_by_ref_mut(r).unwrap().properties.insert(ustr(key), v);
                    d.mark_prop(r, ustr(key));
                }
            }
            _ => {
                // (the journal starts over)
                if roll(6) == 0 {
                    d.mark_all();
                }
            }
        }
    }
}

/// Whether VMs made now use the plain version: an Actor's is made in the
/// engine, out of a test's reach. (Another test's Actor may get it, too; it
/// tells the same.)
static PLAIN_ACTORS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// How many VMs got it that way.
static PLAIN_MADE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// `[Name = "..."]` is `#...`, and takes what `#` can't.
#[test]
fn a_name_can_be_asked_for_as_a_property() {
    let src = r##"
        local f = Instance.new("Folder", workspace)
        for _, n in { "A", "A b", "", "a", "A" } do Instance.new("Part", f).Name = n end
        for _, q in { "A", "A b", "", "a", "none" } do
            local want = 0
            for _, i in f:GetDescendants() do if i.Name == q then want += 1 end end
            local found = f:QueryDescendants(string.format("Folder, [Name = \"%s\"]", q))
            local h = game:GetService("CollectionService"):CreateCollection(string.format("Part[Name = \"%s\"]", q), f)
            print("SAME", q, want == #found, want == h:GetCount())
        end
        print("SAME", "ordered", not pcall(f.QueryDescendants, f, "[Name < B]"), true)
    "##;
    let mut d = Document::new_place();
    let sss = d.find_child(d.dom.root_ref(), "ServerScriptService").unwrap();
    let s = d.dom.insert(sss, InstanceBuilder::new("Script").with_name("T").with_property("Source", src.to_string()));
    let rt = Runtime::new().unwrap();
    rt.enter(World::new(d, RunMode::Run));
    rt.bind_globals().unwrap();
    rt.run_script(s);
    let out = rt.leave().output;
    let same = out.iter().filter(|(_, t)| t.starts_with("SAME") && t.contains("true true")).count();
    assert_eq!(same, 6, "{out:?}");
}

/// Called as a VM's services are installed.
pub(in super::super) fn install(lua: &Lua) -> mlua::Result<()> {
    if PLAIN_ACTORS.load(std::sync::atomic::Ordering::SeqCst) {
        use_plain(lua)?;
        PLAIN_MADE.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
    Ok(())
}

/// `actor`: the script is an Actor's, in a VM of its own.
fn told(seed: u64, plain: bool, actor: bool) -> Vec<String> {
    let mut d = Document::new_place();
    let root = d.dom.root_ref();
    let ws = d.find_child(root, "Workspace").unwrap();
    let mode = if seed % 3 == 0 { 1 } else { 2 };
    d.dom.get_by_ref_mut(ws).unwrap().properties.insert(ustr("SignalBehavior2"), Variant::Enum(rbx_dom_weak::types::Enum::from_u32(mode)));
    let sss = d.find_child(root, "ServerScriptService").unwrap();
    if seed % 5 == 0 {
        // (enough instances that what is looked for is scanned for)
        let away = d.find_child(root, "ReplicatedStorage").unwrap();
        for _ in 0..1500 {
            d.dom.insert(away, InstanceBuilder::new("Configuration"));
        }
    }
    let source = SCRIPT.replace("SEED", &seed.to_string());
    let parent = if actor { d.dom.insert(sss, InstanceBuilder::new("Actor")) } else { sss };
    let s = d.dom.insert(parent, InstanceBuilder::new("Script").with_name("T").with_property("Source", source));
    let rt = Runtime::new().unwrap();
    rt.enter(World::new(d, RunMode::Run));
    rt.bind_globals().unwrap();
    rt.world_mut().unwrap().script_timeout = Some(0.0);
    let made = PLAIN_MADE.load(std::sync::atomic::Ordering::SeqCst);
    if actor {
        PLAIN_ACTORS.store(plain, std::sync::atomic::Ordering::SeqCst);
    } else if plain {
        use_plain(&rt.lua).unwrap();
    }
    rt.run_script(s);
    let mut n = seed;
    for _ in 0..90 {
        rt.step(1.0 / 60.0);
        arrive(&rt, &mut n);
    }
    if actor && plain {
        assert!(PLAIN_MADE.load(std::sync::atomic::Ordering::SeqCst) > made, "the Actor's VM has the engine's version");
    }
    if actor {
        // (the other comparison, running beside this one, leaves it alone)
        PLAIN_ACTORS.store(false, std::sync::atomic::Ordering::SeqCst);
    }
    let out = rt.leave().output;
    let log = out.iter().find_map(|(_, t)| t.strip_prefix("LOG\n"));
    // (a seed can have the script wait for what never comes)
    let log = log.unwrap_or_default();
    log.lines().map(|l| l.split("  —").next().unwrap_or("").to_string()).collect()
}

#[test]
fn collections_tell_what_the_plain_version_tells() {
    compare(false, 40);
}

/// An Actor's collections are brought up to date only when an instance is
/// destroyed there: what gathers until then is not lost, nor told in another
/// order.
#[test]
fn collections_of_an_actor_tell_what_the_plain_version_tells() {
    compare(true, 20);
}

/// RUSTUDIO_COLLECTIONS_SEEDS=from-to tries others. `least`: how many
/// callbacks a seed makes on average, or the script tries too little.
fn compare(actor: bool, least: u64) {
    let seeds = std::env::var("RUSTUDIO_COLLECTIONS_SEEDS").unwrap_or("1-12".to_string());
    let (from, to) = seeds.split_once('-').and_then(|(a, b)| Some((a.parse().ok()?, b.parse().ok()?))).expect("from-to");
    let (mut lines, mut calls) = (0, 0);
    for seed in from..=to {
        let (plain, engine) = (told(seed, true, actor), told(seed, false, actor));
        if let Some(at) = (0..plain.len().max(engine.len())).find(|i| plain.get(*i) != engine.get(*i)) {
            let from = at.saturating_sub(12);
            let show = |l: &[String]| l[from.min(l.len())..(at + 6).min(l.len())].join("\n  ");
            let made: Vec<&String> = plain[..at.min(plain.len())].iter().filter(|l| l.starts_with("create")).collect();
            panic!("seed {seed}, line {at}:\nplain\n  {}\nengine\n  {}\nmade {made:#?}", show(&plain), show(&engine));
        }
        lines += plain.len();
        calls += plain.iter().filter(|l| [" added ", " removed ", " changed "].iter().any(|w| l.contains(w))).count();
    }
    assert!(calls as u64 > least * (to - from + 1), "{calls} callbacks in {lines} lines");
}

/// A query finds the same, in the same order, however it is looked up.
#[test]
fn a_collection_and_query_descendants_agree_on_a_large_tree() {
    let src = r##"
        local CS = game:GetService("CollectionService")
        for i = 1, 60 do
            local m = Instance.new("Model")
            m.Name = "M" .. i % 7
            for j = 1, 30 do
                local p = Instance.new(if j == 3 then "Seat" elseif j == 4 then "Folder" else "Part")
                p.Name = "P" .. j
                if (i + j) % 40 == 0 then p:AddTag("T") end
                p.Parent = m
            end
            m.Parent = workspace
        end
        workspace.M3.Parent = workspace.M1
        workspace.M5.P3.Parent = workspace
        for _, q in { "Seat", "#P7", "Seat#P3", "Part", ".T", "Part.T", "Seat, .T", "Model > Seat", "#M1 >> Seat", ":not(Part)", "Folder, #M2" } do
            for _, root in { workspace, workspace.M1, game } do
                local want = {}
                for _, i in root:QueryDescendants(q) do want[i] = true end
                local order = {}
                for _, i in root:GetDescendants() do if want[i] then table.insert(order, i) end end
                local h = CS:CreateCollection(q, root)
                local got = {}
                h.OnAdded = function(i) table.insert(got, i) end
                task.wait()
                local same = #got == #order
                for n, i in order do same = same and got[n] == i end
                print("SAME", q, root.Name, same, #order > 0)
                h:Destroy()
            end
        end
    "##;
    let mut d = Document::new_place();
    let sss = d.find_child(d.dom.root_ref(), "ServerScriptService").unwrap();
    let s = d.dom.insert(sss, InstanceBuilder::new("Script").with_name("T").with_property("Source", src.to_string()));
    let rt = Runtime::new().unwrap();
    rt.enter(World::new(d, RunMode::Run));
    rt.bind_globals().unwrap();
    rt.run_script(s);
    for _ in 0..50 {
        rt.step(1.0 / 60.0);
    }
    let out = rt.leave().output;
    let same: Vec<&str> = out.iter().map(|(_, t)| t.as_str()).filter(|t| t.starts_with("SAME")).collect();
    assert_eq!(same.len(), 33, "{out:?}");
    assert!(same.iter().all(|t| t.contains("true true") || t.contains("M1 true")), "{same:#?}");
}

/// A collection an Actor's script makes reads the journal at a place of its
/// own: an instance another script brought is told of with the Actor's next
/// destroyed one.
#[test]
fn a_collection_in_an_actor_is_told_of_changes() {
    let mut d = Document::new_place();
    let root = d.dom.root_ref();
    let sss = d.find_child(root, "ServerScriptService").unwrap();
    let script = |source: &str| InstanceBuilder::new("Script").with_name("T").with_property("Source", source.to_string());
    let actor = d.dom.insert(sss, InstanceBuilder::new("Actor"));
    let inner = d.dom.insert(
        actor,
        script(
            r#"
            local h = game:GetService("CollectionService"):CreateCollection("Part.T", workspace)
            h.OnAdded = function(i) print("TOLD added " .. i.Name) end
            h.OnRemoved = function(i) print("TOLD removed " .. i.Name) end
            task.wait()
            local p = Instance.new("Part")
            p.Name = "One"
            p:AddTag("T")
            p.Parent = workspace
            for _ = 1, 5 do task.wait() end
            p:Destroy()
            "#,
        ),
    );
    let outer = d.dom.insert(
        sss,
        script(
            r#"
            for _ = 1, 3 do task.wait() end
            local p = Instance.new("Part")
            p.Name = "Two"
            p:AddTag("T")
            p.Parent = workspace
            "#,
        ),
    );
    let rt = Runtime::new().unwrap();
    rt.enter(World::new(d, RunMode::Run));
    rt.bind_globals().unwrap();
    rt.run_script(inner);
    rt.run_script(outer);
    for _ in 0..20 {
        rt.step(1.0 / 60.0);
    }
    let out = rt.leave().output;
    let told: Vec<&str> = out.iter().filter_map(|(_, t)| t.split("  —").next()?.strip_prefix("TOLD ")).collect();
    assert_eq!(told, ["added One", "removed One", "added Two"], "{out:?}");
}
