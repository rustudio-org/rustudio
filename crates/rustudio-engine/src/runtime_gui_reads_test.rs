//! The layout properties scripts read (AbsolutePosition, AbsoluteSize,
//! AbsoluteRotation, TextBounds, AbsoluteContentSize, AbsoluteCanvasSize,
//! AbsoluteWindowSize) after random edits of random GUI trees: what is kept
//! between reads must be what laying everything out again gives, and the
//! Changed signals the same ones in the same order.

use super::*;
use crate::gui_perf_bench::{client_runtime, draw_frame};
use crate::runtime::Runtime;
use rustudio_core::assets::AssetStore;

/// Makes a random GUI and edits it; `step` returns everything it made, and
/// what reading each gave in the same script, right after the edits.
const EDITS: &str = r##"
local seed, listen = ...
local rng = Random.new(seed)
local function int(a, b) return rng:NextInteger(a, b) end
local function pick(t) return t[int(1, #t)] end
local function enum(e) return function() return pick(e:GetEnumItems()) end end
local function of(...) local t = { ... } return function() return pick(t) end end
local function num(a, b) return function() return int(a, b) end end
local function dim() return UDim.new(pick({ 0, 0, 0, 0.25, 0.5, 1 }), int(-4, 30)) end
local function dim2() return UDim2.new(dim(), dim()) end
local function size() return UDim2.new(pick({ 0, 0, 0.5, 1 }), int(0, 120), pick({ 0, 0, 0.5, 1 }), int(0, 60)) end
local function vec(a, b) return function() return Vector2.new(int(a, b), int(a, b)) end end
local yes = of(true, true, true, false)
local function words() return string.rep(pick({ "a", "word ", "<b>two</b> ", "l\n", "wide WIDE " }), int(0, 8)) end

local object = {
    Size = size, Position = dim2, AnchorPoint = function() return Vector2.new(pick({ 0, 0.5, 1 }), pick({ 0, 0.5, 1 })) end,
    Rotation = of(0, 0, 0, 30, 90, -45), AutomaticSize = enum(Enum.AutomaticSize), SizeConstraint = enum(Enum.SizeConstraint),
    LayoutOrder = num(-3, 3), Visible = yes, ZIndex = num(0, 3), BorderSizePixel = num(0, 3), BorderMode = enum(Enum.BorderMode),
    Name = of("a", "b", "c", "d"), BackgroundTransparency = of(0, 1), ClipsDescendants = yes,
}
local text = {
    Text = words, TextSize = num(6, 30), TextWrapped = yes, TextScaled = of(true, false, false), RichText = yes,
    LineHeight = of(1, 1, 1.5), TextTruncate = enum(Enum.TextTruncate), Font = of(Enum.Font.Gotham, Enum.Font.SourceSans, Enum.Font.Code),
    TextXAlignment = enum(Enum.TextXAlignment),
}
local function with(a, b) local t = table.clone(a) for k, v in b do t[k] = v end return t end
local sorted = {
    SortOrder = of(Enum.SortOrder.LayoutOrder, Enum.SortOrder.Name), FillDirection = enum(Enum.FillDirection),
    HorizontalAlignment = enum(Enum.HorizontalAlignment), VerticalAlignment = enum(Enum.VerticalAlignment),
}
local box = with(text, { PlaceholderText = words, MultiLine = yes })
local OBJECTS = {
    Frame = object, TextLabel = with(object, text), TextButton = with(object, text), TextBox = with(object, box),
    ImageLabel = object, ImageButton = with(object, { Style = enum(Enum.ButtonStyle) }), CanvasGroup = object, Folder = { Name = object.Name },
    ScrollingFrame = with(object, {
        CanvasSize = size, AutomaticCanvasSize = enum(Enum.AutomaticSize), CanvasPosition = vec(0, 60), ScrollBarThickness = num(0, 14),
        ScrollingDirection = enum(Enum.ScrollingDirection), VerticalScrollBarInset = enum(Enum.ScrollBarInset),
        HorizontalScrollBarInset = enum(Enum.ScrollBarInset),
    }),
}
local PARTS = {
    UIListLayout = with(sorted, { Padding = dim, Wraps = of(true, false, false), HorizontalFlex = enum(Enum.UIFlexAlignment), VerticalFlex = enum(Enum.UIFlexAlignment), ItemLineAlignment = enum(Enum.ItemLineAlignment) }),
    UIGridLayout = with(sorted, { CellSize = size, CellPadding = dim2, FillDirectionMaxCells = num(0, 3), StartCorner = enum(Enum.StartCorner) }),
    UIPageLayout = with(sorted, { Padding = dim }),
    UITableLayout = with(sorted, { Padding = dim2, FillEmptySpaceColumns = yes, MajorAxis = enum(Enum.TableMajorAxis) }),
    UIPadding = { PaddingLeft = dim, PaddingRight = dim, PaddingTop = dim, PaddingBottom = dim },
    UIScale = { Scale = of(0.5, 1, 1, 1.5, 2) },
    UIAspectRatioConstraint = { AspectRatio = of(0.5, 1, 2), AspectType = enum(Enum.AspectType), DominantAxis = enum(Enum.DominantAxis) },
    UISizeConstraint = { MinSize = vec(0, 40), MaxSize = vec(30, 200) },
    UITextSizeConstraint = { MinTextSize = num(1, 9), MaxTextSize = num(10, 30) },
    UIFlexItem = { FlexMode = enum(Enum.UIFlexMode), GrowRatio = num(0, 3), ShrinkRatio = num(0, 3), ItemLineAlignment = enum(Enum.ItemLineAlignment) },
    UIStroke = { Thickness = num(0, 4), ApplyStrokeMode = enum(Enum.ApplyStrokeMode) },
    UIGradient = { Offset = vec(-1, 1), Rotation = num(0, 90) },
}
local OBJECT_NAMES = { "Frame", "Frame", "Frame", "TextLabel", "TextLabel", "TextButton", "TextBox", "ImageLabel", "ImageButton", "CanvasGroup", "Folder", "ScrollingFrame" }
local PART_NAMES = { "UIListLayout", "UIListLayout", "UIListLayout", "UIGridLayout", "UIPageLayout", "UITableLayout", "UIPadding", "UIPadding", "UIScale", "UIAspectRatioConstraint", "UISizeConstraint", "UITextSizeConstraint", "UIFlexItem", "UIStroke", "UIGradient" }
local READS = { "AbsolutePosition", "AbsoluteSize", "AbsoluteRotation", "TextBounds", "AbsoluteContentSize", "AbsoluteCanvasSize", "AbsoluteWindowSize" }

local made, log, did = {}, {}, {}
local function numbers(o)
    local t = {}
    for _, name in READS do
        local ok, v = pcall(function() return o[name] end)
        if ok then
            if type(v) == "number" then table.insert(t, v) else table.insert(t, v.X) table.insert(t, v.Y) end
        end
    end
    return t
end
local function note(o, props)
    local id = #made + 1
    made[id] = { o = o, props = props }
    if listen and (o:IsA("GuiBase2d") or o:IsA("UIGridStyleLayout")) then
        for _, name in READS do
            pcall(function()
                o:GetPropertyChangedSignal(name):Connect(function()
                    table.insert(log, `{id} {name} {o[name]}`)
                end)
            end)
        end
    end
    return o
end
local function change(m, n)
    local names = {}
    for k in m.props do table.insert(names, k) end
    table.sort(names)
    for _ = 1, n do
        local k = pick(names)
        m.o[k] = m.props[k]()
        table.insert(did, `  {table.find(made, m)} {k} = {m.o[k]}`)
    end
end
local function add(class, props, parent)
    local o = note(if int(1, 4) == 1 then Instance.new(class, parent) else Instance.new(class), props)
    change(made[#made], int(2, 7))
    if pick({ true, false }) then o.Parent = parent else o.Parent = parent change(made[#made], 1) end
    return o
end
local function any() return pick(made) end
local function holder()
    for _ = 1, 50 do
        local m = any()
        if OBJECTS[m.o.ClassName] or m.o:IsA("LayerCollector") then return m.o end
    end
    return made[1].o
end
local function grow()
    if int(1, 5) <= 3 then
        local class = pick(OBJECT_NAMES)
        add(class, OBJECTS[class], holder())
    else
        local class = pick(PART_NAMES)
        add(class, PARTS[class], holder())
    end
end

local gui = game:GetService("Players").LocalPlayer.PlayerGui
local part = Instance.new("Part")
part.Size = Vector3.new(8, 6, 1)
part.Position = Vector3.new(0, 0, -20)
part.Anchored = true
part.Parent = workspace
local roots = {
    { "ScreenGui", { IgnoreGuiInset = yes, Enabled = yes, ScreenInsets = enum(Enum.ScreenInsets) } }, { "ScreenGui", { Enabled = yes } },
    { "SurfaceGui", { CanvasSize = vec(100, 500) } }, { "BillboardGui", { Size = size } },
}
for _, r in roots do
    local o = note(Instance.new(r[1]), r[2])
    if r[1] ~= "ScreenGui" then o.Adornee = part end
    o.Parent = gui
end
note(Instance.new("Frame"), object)
local sheet = Instance.new("StyleSheet")
sheet.Parent = game:GetService("ReplicatedStorage")
for i, rule in { { ".Wide", "Size", UDim2.fromOffset(90, 20) }, { ".Large", "TextSize", 24 }, { ".Grown", "AutomaticSize", Enum.AutomaticSize.XY }, { ".Padded::UIPadding", "PaddingLeft", UDim.new(0, 9) } } do
    local s = Instance.new("StyleRule")
    s.Selector = rule[1]
    s.Priority = i
    s:SetProperty(rule[2], rule[3])
    s.Parent = sheet
end
local link = Instance.new("StyleLink")
link.StyleSheet = sheet
link.Parent = made[2].o
for _ = 1, 45 do grow() end

local function edit()
    local what = int(1, 100)
    local m = any()
    table.insert(did, `edit {what} on {table.find(made, m)} {m.o.ClassName} under {m.o.Parent}`)
    if what <= 45 then
        change(m, 1)
    elseif what <= 50 then
        local k = next(m.props)
        pcall(function() m.o[k] = m.o[k] end)
    elseif what <= 65 then
        grow()
    elseif what <= 80 then
        pcall(function() m.o.Parent = holder() end)
    elseif what <= 84 then
        if not m.o:IsA("LayerCollector") then m.o.Parent = nil end
    elseif what <= 87 then
        if not m.o:IsA("LayerCollector") then m.o:Destroy() end
    elseif what <= 92 then
        local tag = pick({ "Wide", "Large", "Grown", "Padded" })
        if m.o:HasTag(tag) then m.o:RemoveTag(tag) else m.o:AddTag(tag) end
    elseif what <= 95 then
        pcall(function() m.o:ClearAllChildren() end)
    else
        part.Position += Vector3.new(0, 0.1, 0)
    end
end

local M = {}
-- the last step's edits, for a failure
function M.did() return table.concat(did, "\n") end
function M.step()
    table.clear(did)
    for _ = 1, pick({ 1, 1, 1, 2, 5 }) do
        -- (one that fails, in what the engine took away or under itself, is part of it)
        pcall(edit)
        for _ = 1, int(0, 3) do numbers(any().o) end
    end
    local objects, reads = {}, {}
    for i, m in made do
        objects[i] = m.o
        reads[i] = numbers(m.o)
    end
    return objects, reads
end
function M.log()
    local l = log
    log = {}
    return table.concat(l, "\n")
end
return M
"##;

/// The same reads with nothing kept from before.
fn from_nothing(w: &mut World, r: Ref) -> Vec<f32> {
    let kept = (
        std::mem::take(&mut w.abs_memo),
        std::mem::take(&mut w.text_memo),
        std::mem::take(&mut w.read_layout),
        std::mem::take(&mut w.kept_sizes),
    );
    let class = w.d().class_of(r).unwrap();
    let mut out = Vec::new();
    if doc::is_a(&class, "GuiBase2d") {
        let b = abs_now(w, r);
        out.extend([b.pos[0], b.pos[1], b.size[0], b.size[1], b.rot]);
    }
    if doc::is_a(&class, "TextLabel") || doc::is_a(&class, "TextButton") || doc::is_a(&class, "TextBox") {
        w.read_layout.clear();
        out.extend(text_bounds_read(w, r));
    }
    if doc::is_a(&class, "UIGridStyleLayout") {
        out.extend(content_size_now(w, r));
    }
    if class == "ScrollingFrame" {
        let (canvas, window) = scrolling_sizes(w, r);
        out.extend([canvas[0], canvas[1], window[0], window[1]]);
    }
    (w.abs_memo, w.text_memo, w.read_layout, w.kept_sizes) = kept;
    out
}

struct Edited {
    rt: Runtime,
    edits: mlua::Table,
    ctx: egui::Context,
    gui: crate::gui::Gui,
    store: AssetStore,
    frame: u64,
}

impl Edited {
    fn new(seed: u64, listen: bool) -> Self {
        let (rt, _) = client_runtime();
        rt.world_mut().unwrap().input.gui_layout_gen = 1;
        let env = crate::globals_parity::harness_env(&rt.lua).unwrap();
        let edits = rt.lua.load(EDITS).set_name("=edits").set_environment(env).call((seed, listen)).unwrap();
        Self { rt, edits, ctx: Default::default(), gui: Default::default(), store: Default::default(), frame: 1 }
    }

    /// The layout as Play draws it and hands it over.
    fn draw(&mut self) {
        self.frame += 1;
        let mut w = self.rt.world_mut().unwrap();
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 720.0));
        let cam = rustudio_render::camera::Camera::default();
        draw_frame(&self.ctx, &mut self.gui, w.dm(), &cam, &mut self.store, rect, None, false);
        w.input.gui_layout = self.gui.layout.clone();
        w.input.gui_layout_gen = self.frame;
    }

    fn step(&self) -> (Vec<Ref>, Vec<Vec<f32>>) {
        let (objects, reads): (Vec<Value>, Vec<Vec<f64>>) =
            self.edits.get::<mlua::Function>("step").unwrap().call(()).unwrap();
        let refs = objects.iter().map(|o| opt_inst(o).unwrap()).collect();
        (refs, reads.into_iter().map(|r| r.into_iter().map(|v| v as f32).collect()).collect())
    }

    fn signals(&self) -> String {
        fire_layout_changes(&self.rt.lua).unwrap();
        self.rt.dispatch();
        self.edits.get::<mlua::Function>("log").unwrap().call(()).unwrap()
    }
}

/// (a `seed` that fails is named; the values are bits apart or not at all)
/// (Tests drawing at the same time may register text faces, which every
/// text measures anew with: what was compared across that is left out.)
#[test]
fn kept_gui_reads_are_what_laying_out_again_gives() {
    crate::gui::prime_text_measure();
    // (compared here instead, with nothing at all kept)
    ABS_RECHECK.set(false);
    let seeds: u64 = std::env::var("RUSTUDIO_GUI_SEEDS").ok().and_then(|v| v.parse().ok()).unwrap_or(8);
    let first: u64 = std::env::var("RUSTUDIO_GUI_SEED").ok().and_then(|v| v.parse().ok()).unwrap_or(1);
    let mut compared = 0usize;
    for seed in first..first + seeds {
        let mut e = Edited::new(seed, false);
        for step in 0..60 {
            if seed % 3 != 0 && step % 7 == 6 {
                e.draw();
                e.signals();
            } else if step % 5 == 4 {
                e.signals();
            }
            let faces = crate::gui::text_measure_gen();
            let (refs, reads) = e.step();
            let mut w = e.rt.world_mut().unwrap();
            let engine = (step % 11 == 10).then(|| refs[6 + step % 30]).filter(|&r| w.d().exists(r));
            for (i, (&r, read)) in refs.iter().zip(&reads).enumerate() {
                if !w.d().exists(r) {
                    continue;
                }
                let fresh = from_nothing(&mut w, r);
                if crate::gui::text_measure_gen() != faces {
                    compared += 1000;
                    break;
                }
                let same = |a: &f32, b: &f32| a == b || a.is_nan() && b.is_nan();
                if fresh.len() != read.len() || !fresh.iter().zip(read).all(|(a, b)| same(a, b)) {
                    let class = w.d().class_of(r);
                    drop(w);
                    let did: String = e.edits.get::<mlua::Function>("did").unwrap().call(()).unwrap();
                    panic!("seed {seed}, step {step}, object {} ({class:?}): kept {read:?}, laid out again {fresh:?}\n{did}", i + 1);
                }
                compared += fresh.len();
            }
            // what the engine takes away itself, no script's removal
            if let Some(r) = engine {
                w.dm().remove(&[r]);
                drop(w);
                e.signals();
            }
        }
    }
    assert!(compared > 10_000, "{compared}");
}

/// The signals of the layout properties don't depend on what was kept: each
/// object fires the same ones in the same order. (Which object fires first
/// is up to the set they listen in, and that to their random ids.)
#[test]
fn kept_gui_reads_fire_the_same_signals() {
    crate::gui::prime_text_measure();
    let faces = crate::gui::text_measure_gen();
    let mut fired = 0usize;
    'seeds: for seed in 101..107 {
        let mut pair = [Edited::new(seed, true), Edited::new(seed, true)];
        for step in 0..40 {
            let logs = [0, 1].map(|k| {
                let e = &mut pair[k];
                let forget = |e: &Edited| {
                    let mut w = e.rt.world_mut().unwrap();
                    w.abs_memo.clear();
                    w.text_memo.clear();
                    w.read_layout.clear();
                    w.kept_sizes.clear();
                };
                if k == 1 {
                    forget(e);
                }
                e.step();
                if step % 6 == 5 {
                    e.draw();
                }
                if k == 1 {
                    forget(e);
                }
                let log = e.signals();
                let mut lines: Vec<String> = log.lines().map(str::to_owned).collect();
                lines.sort_by_key(|l| l.split(' ').next().unwrap().parse::<u32>().unwrap());
                lines
            });
            if crate::gui::text_measure_gen() != faces {
                fired = usize::MAX;
                break 'seeds;
            }
            assert_eq!(logs[0], logs[1], "seed {seed}, step {step}");
            fired += logs[0].len();
        }
    }
    assert!(fired > 300, "{fired}");
}
