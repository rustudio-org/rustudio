//! StudioCaptureService: a plugin's screenshots of the 3D view, once the
//! person allowed them (plugin_store/permissions.rs).
//!
//! From Roblox's docs of StudioCaptureService and StudioScreenshotCapture:
//! the options and what makes them invalid, a capture filled in later with
//! its errors kept on it, the states of BufferStatus, GetBuffer's and
//! ScaleAsync's refusals. They don't give the messages, what CaptureSize is
//! when left out (here: the rest of the view) or the largest image (here:
//! MAX_SIDE); those are estimates. Sizes are pixels of the view as drawn.
//!
//! `UICaptureMode.All` is cut out of the window's own picture, so it also has
//! what the editor draws over the view (selection, the axis compass);
//! `None` is the scene alone.

use std::collections::HashMap;
use std::sync::mpsc::{Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};

use mlua::{Lua, MultiValue, Table, Value};
use rbx_dom_weak::types::{EnumItem, Ref, Variant, Vector2};
use rbx_dom_weak::ustr;
use rustudio_core::time::{Duration, Instant};
use rustudio_engine::ltypes::{LEnumItem, LVector2};

use super::*;
use crate::plugin_host::permissions::{self, Decision};

/// The longest side of an image asked for. An estimate.
const MAX_SIDE: f32 = 8192.0;
/// How long a capture waits for the view to be drawn. An estimate.
const WAIT: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DataModel {
    Edit,
    Server,
    Client,
}

/// RGBA8 pixels, top row first.
#[derive(Clone)]
pub struct Pixels {
    pub size: [u32; 2],
    pub rgba: Arc<Vec<u8>>,
}

struct Taken {
    pixels: Pixels,
    /// The file, for Format PNG.
    png: Option<Vec<u8>>,
    /// The whole view's size.
    view: [u32; 2],
}

struct Request {
    from: DataModel,
    ui: bool,
    position: [u32; 2],
    size: Option<[u32; 2]>,
    output: Option<[u32; 2]>,
    pixelated: bool,
    png: bool,
    asked: Instant,
    reply: Sender<Result<Taken, String>>,
}

/// What the editor's frame and the plugins' DataModels share (a Play
/// DataModel runs on a thread of its own).
struct Shared {
    /// The DataModel the 3D view shows, and the view's size.
    active: DataModel,
    view: [u32; 2],
    requests: Vec<Request>,
    /// A picture of the window was asked for.
    window_asked: bool,
}

impl Shared {
    const NEW: Shared = Shared { active: DataModel::Edit, view: [0; 2], requests: Vec::new(), window_asked: false };
}

fn shared() -> std::sync::MutexGuard<'static, Shared> {
    #[cfg(not(test))]
    let shared = {
        static SHARED: Mutex<Shared> = Mutex::new(Shared::NEW);
        &SHARED
    };
    // (tests run several editors at once, each on its thread)
    #[cfg(test)]
    let shared = {
        thread_local!(static SHARED: &'static Mutex<Shared> = Box::leak(Box::new(Mutex::new(Shared::NEW))));
        SHARED.with(|s| *s)
    };
    shared.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Default)]
struct Capture {
    waiting: Option<Receiver<Result<Taken, String>>>,
    taken: Option<Taken>,
    errors: Vec<String>,
}

/// StudioScreenshotCapture instance → its image.
#[derive(Default)]
struct Captures(HashMap<Ref, Capture>);

fn data_model(lua: &Lua) -> mlua::Result<DataModel> {
    let w = world(lua)?;
    Ok(match (w.mode, w.side) {
        (RunMode::Edit, _) => DataModel::Edit,
        (_, Side::Server) => DataModel::Server,
        (_, Side::Client) => DataModel::Client,
    })
}

fn cut(p: &Pixels, [x, y]: [u32; 2], [w, h]: [u32; 2]) -> Vec<u8> {
    let row = p.size[0] as usize * 4;
    let mut out = Vec::with_capacity((w * h * 4) as usize);
    for line in p.rgba.chunks_exact(row).skip(y as usize).take(h as usize) {
        out.extend_from_slice(&line[x as usize * 4..(x + w) as usize * 4]);
    }
    out
}

fn resized(rgba: Vec<u8>, from: [u32; 2], to: [u32; 2], pixelated: bool) -> Result<Vec<u8>, String> {
    if from == to {
        return Ok(rgba);
    }
    let img = image::RgbaImage::from_raw(from[0], from[1], rgba).ok_or("The image's size is wrong")?;
    let filter = if pixelated { image::imageops::FilterType::Nearest } else { image::imageops::FilterType::Triangle };
    Ok(image::imageops::resize(&img, to[0], to[1], filter).into_raw())
}

fn encoded(rgba: Vec<u8>, size: [u32; 2], view: [u32; 2], png: bool) -> Result<Taken, String> {
    let png = if png {
        let mut out = std::io::Cursor::new(Vec::new());
        image::write_buffer_with_format(&mut out, &rgba, size[0], size[1], image::ExtendedColorType::Rgba8, image::ImageFormat::Png)
            .map_err(|e| e.to_string())?;
        Some(out.into_inner())
    } else {
        None
    };
    Ok(Taken { pixels: Pixels { size, rgba: Arc::new(rgba) }, png, view })
}

/// Runs `f` off the frame, where there are threads.
fn aside(f: impl FnOnce() + Send + 'static) {
    #[cfg(not(target_arch = "wasm32"))]
    let _ = std::thread::Builder::new().name("rustudio-capture".into()).spawn(f);
    #[cfg(target_arch = "wasm32")]
    f();
}

impl Request {
    /// Its part of the view, sized and encoded; the picture is refused rather
    /// than clipped when it doesn't hold the part asked for.
    fn image(&self, view: &Pixels) -> Result<Taken, String> {
        let [x, y] = self.position;
        let rest = [view.size[0].saturating_sub(x), view.size[1].saturating_sub(y)];
        let size = self.size.unwrap_or(rest);
        if size[0] == 0 || size[1] == 0 || size[0] > rest[0] || size[1] > rest[1] {
            return Err(format!(
                "The region at ({x}, {y}) of {}x{} isn't inside the {}x{} view",
                size[0], size[1], view.size[0], view.size[1]
            ));
        }
        let output = self.output.unwrap_or(size);
        encoded(resized(cut(view, self.position, size), size, output, self.pixelated)?, output, view.size, self.png)
    }
}

/// The editor's frame, once the view is drawn: `active` is what it shows.
/// `scene` reads it without UI; `window` is a picture of it as shown, once one
/// arrived. Returns whether such a picture is wanted.
fn serve(active: DataModel, view: [u32; 2], scene: impl FnOnce() -> Option<Pixels>, window: Option<Pixels>) -> bool {
    let mut s = shared();
    s.active = active;
    s.view = view;
    if s.requests.is_empty() {
        s.window_asked = false;
        return false;
    }
    let scene = if s.requests.iter().any(|r| !r.ui) { scene() } else { None };
    for r in std::mem::take(&mut s.requests) {
        let picture = if r.ui { &window } else { &scene };
        if r.from != active {
            let _ = r.reply.send(Err("This is not the active DataModel".into()));
        } else if let Some(p) = picture.clone() {
            aside(move || {
                let _ = r.reply.send(r.image(&p));
            });
        } else if r.asked.elapsed() > WAIT {
            let _ = r.reply.send(Err("The 3D view isn't being drawn".into()));
        } else {
            s.requests.push(r);
        }
    }
    let ask = !s.window_asked && s.requests.iter().any(|r| r.ui);
    s.window_asked = (s.window_asked && window.is_none()) || ask;
    ask
}

impl crate::app::Editor {
    /// Takes the pictures plugins asked for, after the frame drew the view.
    pub(crate) fn plugin_capture_tick(&mut self, ctx: &egui::Context) {
        const TAG: &str = "rustudio-plugin-capture";
        let front = self.mcp_view();
        let active = match front {
            None => DataModel::Edit,
            Some("client") => DataModel::Client,
            Some(_) => DataModel::Server,
        };
        let slot = self.mcp_front_client().map(|c| c.client_id);
        let view = self.game.renderer.as_ref().and_then(|r| match slot {
            Some(slot) => r.extra_viewport_size(slot),
            None => r.display_size(),
        });
        let view = view.unwrap_or_default();
        let idle = shared().requests.is_empty();
        let window = (!idle).then(|| {
            ctx.input(|i| i.raw.events.iter().find_map(|e| match e {
                egui::Event::Screenshot { user_data, image, .. }
                    if user_data.data.as_ref().is_some_and(|d| d.downcast_ref::<&str>() == Some(&TAG)) => Some(image.clone()),
                _ => None,
            }))
        });
        let window = window.flatten().map(|image| {
            let (x, y, w, h) = crate::app::view_pixels(self.game.viewport_rect, ctx.pixels_per_point(), image.size);
            let mut rgba = Vec::with_capacity(w * h * 4);
            for line in image.pixels.chunks_exact(image.size[0].max(1)).skip(y).take(h) {
                rgba.extend(line[x..x + w].iter().flat_map(|p| [p.r(), p.g(), p.b(), 255]));
            }
            Pixels { size: [w as u32, h as u32], rgba: Arc::new(rgba) }
        });
        let drawn = self.hud.viewport_drawn;
        let ask = serve(active, view, || {
            #[cfg(not(target_arch = "wasm32"))]
            if drawn {
                let (w, h, mut rgba) = self.mcp_read_view(|r, rs| r.read_frame(rs))?;
                rgba.chunks_exact_mut(4).for_each(|p| p[3] = 255);
                return Some(Pixels { size: [w, h], rgba: Arc::new(rgba) });
            }
            let _ = drawn;
            None
        }, window);
        if ask && drawn {
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::new(TAG)));
        } else if ask {
            shared().window_asked = false;
        }
        if !idle {
            ctx.request_repaint();
        }
    }
}

// ------------------------------------------------------------- the Luau side

fn set(lua: &Lua, r: Ref, values: Vec<(&'static str, Variant)>) -> mlua::Result<()> {
    let mut changed = Vec::new();
    if let Some(i) = world(lua)?.dm().dom.get_by_ref_mut(r) {
        for (name, value) in values {
            if i.properties.insert(ustr(name), value.clone()).as_ref() != Some(&value) {
                changed.push(name);
            }
        }
    }
    for name in changed {
        notify_prop_in(lua, r, name);
    }
    Ok(())
}

fn status(name: &str) -> (&'static str, Variant) {
    let value = LEnumItem::from_name("StudioCaptureBufferStatus", name).map_or(0, |e| e.value);
    ("BufferStatus", Variant::EnumItem(EnumItem { ty: "StudioCaptureBufferStatus".into(), value }))
}

fn vector2([x, y]: [u32; 2]) -> Variant {
    Variant::Vector2(Vector2::new(x as f32, y as f32))
}

/// A new capture; ones no script holds any more go.
fn make(lua: &Lua, values: Vec<(&'static str, Variant)>, capture: Capture) -> mlua::Result<Ref> {
    let r = rustudio_engine::runtime::ext::create_any(lua, "StudioScreenshotCapture")?;
    set(lua, r, values)?;
    if lua.app_data_ref::<Captures>().is_none() {
        lua.set_app_data(Captures::default());
    }
    let w = world(lua)?;
    let mut all = lua.app_data_mut::<Captures>().expect("captures");
    all.0.retain(|r, _| w.d().dom.get_by_ref(*r).is_some());
    all.0.insert(r, capture);
    Ok(r)
}

/// Fills a capture in when its image is there; true once it is settled.
fn poll(lua: &Lua, r: Ref) -> mlua::Result<bool> {
    let result = {
        let mut all = lua.app_data_mut::<Captures>().ok_or_else(|| rt_err("Unknown capture"))?;
        let Some(c) = all.0.get_mut(&r) else { return Ok(true) };
        let Some(rx) = &c.waiting else { return Ok(true) };
        let result = match rx.try_recv() {
            Err(TryRecvError::Empty) => return Ok(false),
            Err(TryRecvError::Disconnected) => Err("The capture stopped unexpectedly".to_string()),
            Ok(result) => result,
        };
        c.waiting = None;
        match result {
            Ok(taken) => {
                let sizes = (taken.pixels.size, taken.view);
                c.taken = Some(taken);
                Some(sizes)
            }
            Err(e) => {
                c.errors.push(e);
                None
            }
        }
    };
    match result {
        Some((size, view)) => {
            let position = match world(lua)?.d().prop(r, "Position") {
                Some(Variant::Vector2(p)) => [p.x as u32, p.y as u32],
                _ => [0; 2],
            };
            let rest = [view[0].saturating_sub(position[0]), view[1].saturating_sub(position[1])];
            set(lua, r, vec![("Resolution", vector2(size)), ("OriginalSize", vector2(rest)), status("Ready")])?;
        }
        None => set(lua, r, vec![status("Error")])?,
    }
    Ok(true)
}

fn capture(lua: &Lua, args: &MultiValue) -> mlua::Result<MultiValue> {
    require_args(args, 1)?;
    let Value::Table(options) = argv(args, 1) else {
        return Err(rt_err("Unable to cast value to Dictionary"));
    };
    let pair = |key: &str| -> mlua::Result<Option<[f32; 2]>> {
        match options.raw_get::<Value>(key)? {
            Value::Nil => Ok(None),
            v => match opt_ud::<LVector2>(&v) {
                Some(v) => Ok(Some([v.0.x, v.0.y])),
                None => Err(rt_err(format!("{key}: Vector2 expected, got {}", lua_type_name(&v)))),
            },
        }
    };
    let choice = |key: &str, ty: &str, default: &str| -> mlua::Result<LEnumItem> {
        rustudio_engine::ltypes::enum_arg(Some(&options.raw_get::<Value>(key)?), ty, default)
    };
    let position = pair("Position")?.unwrap_or_default();
    let (size, output) = (pair("CaptureSize")?, pair("OutputSize")?);
    let resample: Value = options.raw_get("ResampleMode")?;
    let pixelated = choice("ResampleMode", "ResamplerMode", "Default")?.name == "Pixelated";
    let format = choice("Format", "StudioCaptureScreenshotFormat", "RGBA8")?;
    let ui = choice("UICaptureMode", "UICaptureMode", "All")?;

    let mut errors = Vec::new();
    if !position.iter().all(|v| v.is_finite() && *v >= 0.0) {
        errors.push("Position must not be negative".to_string());
    }
    for (name, value) in [("CaptureSize", size), ("OutputSize", output)] {
        if value.is_some_and(|v| !v.iter().all(|n| (1.0..=MAX_SIDE).contains(n))) {
            errors.push(format!("{name} must be positive, and at most {MAX_SIDE} on a side"));
        }
    }
    let whole = |v: [f32; 2]| v.map(|n| n as u32);
    let (position, size, output) = (whole(position), size.map(whole), output.map(whole));
    if output.is_some() && output != size && resample.is_nil() {
        errors.push("ResampleMode is needed when OutputSize differs from CaptureSize".into());
    }
    if cfg!(target_arch = "wasm32") && ui.name == "None" {
        errors.push("rustudio: a screenshot without UI isn't available in the browser".into());
    }
    match permissions::check_screenshot(lua, false) {
        Decision::Allow => {}
        Decision::Deny(e) => errors.push(e),
        Decision::Pending => errors.push("The person hasn't given permission to capture screenshots: call RequestScreenshotPermissionAsync first".into()),
    }
    let from = data_model(lua)?;
    let view = {
        let s = shared();
        if s.active != from {
            errors.push("This is not the active DataModel".into());
        }
        s.view
    };
    let failed = !errors.is_empty();
    let (reply, rx) = std::sync::mpsc::channel();
    let item = |ty: &str, value| Variant::EnumItem(EnumItem { ty: ty.into(), value });
    let r = make(
        lua,
        vec![
            ("Position", vector2(position)),
            ("OriginalSize", vector2([view[0].saturating_sub(position[0]), view[1].saturating_sub(position[1])])),
            ("BufferFormat", item("StudioCaptureScreenshotFormat", format.value)),
            ("UICaptureMode", item("UICaptureMode", ui.value)),
            status(if failed { "Error" } else { "Pending" }),
        ],
        Capture { waiting: (!failed).then_some(rx), taken: None, errors },
    )?;
    if !failed {
        shared().requests.push(Request {
            from,
            ui: ui.name == "All",
            position,
            size,
            output,
            pixelated,
            png: format.name == "PNG",
            asked: Instant::now(),
            reply,
        });
        lua.named_registry_value::<mlua::Function>(WATCH)?.call::<()>(inst_value(lua, r)?)?;
    }
    ret1(inst_value(lua, r)?)
}

/// ScaleAsync's work, begun; its Luau half waits for the new capture.
fn scale(lua: &Lua, (this, strategy, size): (Value, Value, Value)) -> mlua::Result<Value> {
    let this = opt_inst(&this).ok_or_else(|| rt_err("Expected ':' not '.' calling member function ScaleAsync"))?;
    if strategy.is_nil() || size.is_nil() {
        return Err(rt_err(format!("Argument {} missing or nil", if strategy.is_nil() { 1 } else { 2 })));
    }
    let pixelated = rustudio_engine::ltypes::enum_arg(Some(&strategy), "ResamplerMode", "Default")?.name == "Pixelated";
    let Some(size) = opt_ud::<LVector2>(&size) else {
        return Err(rt_err(format!("Vector2 expected, got {}", lua_type_name(&size))));
    };
    if ![size.0.x, size.0.y].iter().all(|n| (1.0..=MAX_SIDE).contains(n)) {
        return Err(rt_err(format!("newSize must be positive, and at most {MAX_SIDE} on a side")));
    }
    let size = [size.0.x as u32, size.0.y as u32];
    let source = lua.app_data_ref::<Captures>().and_then(|all| {
        all.0.get(&this)?.taken.as_ref().map(|t| (t.pixels.clone(), t.png.is_some(), t.view))
    });
    let (pixels, png, view) = source.ok_or_else(|| rt_err("The capture isn't ready"))?;
    let mut inherited: Vec<(&'static str, Variant)> = {
        let w = world(lua)?;
        ["Position", "OriginalSize", "BufferFormat", "UICaptureMode"].into_iter().filter_map(|n| Some((n, w.d().prop(this, n)?))).collect()
    };
    inherited.push(status("Pending"));
    let (reply, rx) = std::sync::mpsc::channel();
    let r = make(lua, inherited, Capture { waiting: Some(rx), ..Default::default() })?;
    aside(move || {
        let rgba = Arc::unwrap_or_clone(pixels.rgba);
        let _ = reply.send(resized(rgba, pixels.size, size, pixelated).and_then(|rgba| encoded(rgba, size, view, png)));
    });
    inst_value(lua, r)
}

fn errors(lua: &Lua, r: Ref) -> mlua::Result<Table> {
    lua.create_sequence_from(lua.app_data_ref::<Captures>().and_then(|all| all.0.get(&r).map(|c| c.errors.clone())).unwrap_or_default())
}

pub fn call(lua: &Lua, class: &str, name: &str, this: Ref, args: &MultiValue) -> Option<mlua::Result<MultiValue>> {
    Some(match (class, name) {
        ("StudioCaptureService", "CanCaptureScreenshot") => (|| {
            let active = shared().active == data_model(lua)?;
            ret1(Value::Boolean(active && permissions::check_screenshot(lua, false) == Decision::Allow))
        })(),
        ("StudioCaptureService", "CaptureScreenshot") => capture(lua, args),
        ("StudioScreenshotCapture", "GetErrors") => errors(lua, this).and_then(|t| ret1(Value::Table(t))),
        ("StudioScreenshotCapture", "GetBuffer") => (|| {
            let buffer = lua.app_data_ref::<Captures>().and_then(|all| {
                let t = all.0.get(&this)?.taken.as_ref()?;
                Some(lua.create_buffer(t.png.as_deref().unwrap_or(&t.pixels.rgba)))
            });
            ret1(Value::Buffer(buffer.ok_or_else(|| rt_err("The capture has no image: BufferStatus isn't Ready"))??))
        })(),
        _ => return None,
    })
}

/// Registry name of the function that fills a capture in as its image comes.
const WATCH: &str = "rustudio_capture_watch";

const LUA_CODE: &str = r#"
local ask, scale, poll, errors = ...
local M = __rs_lua_methods
M.RequestScreenshotPermissionAsync = function(self)
	while true do
		local allowed = ask()
		if allowed ~= nil then return allowed end
		task.wait()
	end
end
M.ScaleAsync = function(self, strategy, newSize)
	local scaled = scale(self, strategy, newSize)
	while not poll(scaled) do task.wait() end
	local failed = errors(scaled)[1]
	if failed then error(failed, 0) end
	return scaled
end
return function(capture)
	task.spawn(function()
		while not poll(capture) do task.wait() end
	end)
end
"#;

pub fn install(lua: &Lua) -> mlua::Result<()> {
    let of = |v: &Value| opt_inst(v).ok_or_else(|| rt_err("Instance expected"));
    let ask = lua.create_function(|lua, ()| {
        Ok(match permissions::check_screenshot(lua, true) {
            Decision::Allow => Some(true),
            Decision::Deny(_) => Some(false),
            Decision::Pending => None,
        })
    })?;
    let scale = lua.create_function(scale)?;
    let poll = lua.create_function(move |lua, c: Value| poll(lua, of(&c)?))?;
    let errors = lua.create_function(move |lua, c: Value| errors(lua, of(&c)?))?;
    let watch: mlua::Function = lua.load(LUA_CODE).set_name("=rustudio.plugin.capture").call((ask, scale, poll, errors))?;
    lua.set_named_registry_value(WATCH, watch)
}

#[cfg(test)]
#[path = "tests_capture.rs"]
mod tests;
