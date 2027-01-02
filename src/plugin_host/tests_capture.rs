//! StudioCaptureService from a plugin, with the editor's frame played by
//! `serve` and an 8x4 view whose pixels say where they are.

use std::sync::atomic::{AtomicU8, Ordering};

use rbx_dom_weak::{InstanceBuilder, WeakDom};

use super::*;
use crate::plugin_host::{PluginHost, PluginSource};
use rustudio_core::doc::Document;

/// Red is x, green is y, blue is `kind`.
fn picture(kind: u8) -> Pixels {
    let rgba = (0..4u8).flat_map(|y| (0..8u8).flat_map(move |x| [x, y, kind, 255])).collect();
    Pixels { size: [8, 4], rgba: Arc::new(rgba) }
}

#[test]
fn a_plugin_gets_the_screenshots_the_person_allowed() {
    static ASKED: AtomicU8 = AtomicU8::new(0);
    crate::plugin_host::tests::temp_data();
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let root = dom.root_ref();
    let source = r#"
        local S = game:GetService("StudioCaptureService")
        local early = S:CaptureScreenshot({})
        print("before", S:CanCaptureScreenshot(), early.BufferStatus.Name, #early:GetErrors(), (pcall(early.GetBuffer, early)))
        print("asked", S:RequestScreenshotPermissionAsync(), S:CanCaptureScreenshot())
        local function done(options)
            local c = S:CaptureScreenshot(options)
            local first = c.BufferStatus.Name
            if first == "Pending" then c:GetPropertyChangedSignal("BufferStatus"):Wait() end
            return c, first
        end
        local c, first = done({ Position = Vector2.new(2, 1), CaptureSize = Vector2.new(3, 2), UICaptureMode = Enum.UICaptureMode.None })
        local b = c:GetBuffer()
        print("scene", first, c.BufferStatus.Name, c.Resolution, c.OriginalSize, buffer.len(b), buffer.readu8(b, 0), buffer.readu8(b, 1), buffer.readu8(b, 2))
        local s = c:ScaleAsync(Enum.ResamplerMode.Pixelated, Vector2.new(6, 4))
        local sb = s:GetBuffer()
        print("scaled", s ~= c, s.Resolution, s.Position, buffer.len(sb), buffer.readu8(sb, 4), buffer.readu8(sb, 8))
        print("bad scale", (pcall(c.ScaleAsync, c, Enum.ResamplerMode.Default, Vector2.new(0, 4))))
        local p = done({ Format = Enum.StudioCaptureScreenshotFormat.PNG })
        print("window", p.Resolution, buffer.readstring(p:GetBuffer(), 1, 3))
        print("outside", select(2, done({ Position = Vector2.new(7, 0), CaptureSize = Vector2.new(3, 2) })), S:CanCaptureScreenshot())
        for _, bad in { { Position = Vector2.new(-1, 0) }, { CaptureSize = Vector2.zero }, { CaptureSize = Vector2.new(2, 2), OutputSize = Vector2.new(4, 4) } } do
            local e = S:CaptureScreenshot(bad)
            print("bad", e.BufferStatus.Name, #e:GetErrors())
        end
        local out = done({ Position = Vector2.new(7, 0), CaptureSize = Vector2.new(3, 2) })
        print("clipped", out.BufferStatus.Name, #out:GetErrors())
        print("end")
    "#;
    dom.insert(root, InstanceBuilder::new("Script").with_name("Main").with_property("Source", source.to_string()));
    let mut doc = Document::new_place();
    let mut h = PluginHost::default();
    // Unanswered until asked for, then allowed two looks later.
    permissions::set_screenshot_check(|plugin, ask| {
        if plugin != "user_Shots.rbxmx" {
            return Decision::Deny("no".into());
        }
        if ask {
            ASKED.fetch_add(1, Ordering::SeqCst);
        }
        if ASKED.load(Ordering::SeqCst) < 3 { Decision::Pending } else { Decision::Allow }
    });
    h.load(PluginSource::Tree { name: "user_Shots.rbxmx".into(), asset_id: None, dom: Arc::new(dom) }).unwrap();
    let mut out: Vec<String> = Vec::new();
    let mut window = None;
    let started = Instant::now();
    while !out.iter().any(|l| l == "end") && started.elapsed() < Duration::from_secs(20) {
        h.tick(&mut doc, 1.0 / 60.0, true, false);
        out.extend(h.take_log().into_iter().map(|(_, t)| t.split("  —").next().unwrap_or("").to_string()));
        // (the window's picture comes a frame after it was asked for)
        window = serve(DataModel::Edit, [8, 4], || Some(picture(1)), window.take()).then(|| picture(2));
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(
        out,
        [
            "before false Error 1 false",
            "asked true true",
            "scene Pending Ready 3, 2 6, 3 24 2 1 1",
            "scaled true 6, 4 2, 1 96 2 3",
            "bad scale false",
            "window 8, 4 PNG",
            "outside Pending true",
            "bad Error 1",
            "bad Error 1",
            "bad Error 1",
            "clipped Error 1",
            "end",
        ]
    );
    // Another DataModel's request isn't answered with this view.
    let (reply, rx) = std::sync::mpsc::channel();
    shared().requests.push(Request {
        from: DataModel::Client,
        ui: false,
        position: [0; 2],
        size: None,
        output: None,
        pixelated: false,
        png: false,
        asked: Instant::now(),
        reply,
    });
    serve(DataModel::Edit, [8, 4], || Some(picture(1)), None);
    assert!(rx.recv().unwrap().is_err());
}
