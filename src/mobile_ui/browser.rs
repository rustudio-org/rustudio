//! Rustudio draws the controls. Only the page rectangle is a native view.
//! No JavaScript bridge, editor credentials or automatic clipboard transfers.
use super::{icon_pill, theme};
use egui::{Context, Id, LayerId, Rect, Ui};
use rustudio_core::time::{Duration, Instant};

#[cfg(target_os = "android")]
use rustudio_core::android_ffi as native;
#[cfg(target_os = "ios")]
use rustudio_core::ios_ffi as native;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod native {
    pub fn browser_status() -> Option<String> {
        None
    }
    thread_local! {
        pub static NAVIGATIONS: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    pub fn update_browser(frame: &str) {
        if frame.is_empty() {
            return;
        }
        let frame: serde_json::Value = serde_json::from_str(frame).unwrap();
        let command = frame["command"].as_str().unwrap();
        if !command.is_empty() {
            NAVIGATIONS.with(|log| log.borrow_mut().push(command.to_owned()));
        }
    }
}

const HOME: &str = "https://www.google.com/";

#[derive(Default, Clone)]
struct Tab {
    editing: bool,
    address: String,
    invalid: bool,
    command: String,
    status: String,
    status_at: Option<Instant>,
    host: Option<(LayerId, Rect)>,
    last_frame: Option<[i32; 4]>,
}

fn id() -> Id {
    Id::new("mobile-browser")
}

fn https_address(input: &str) -> Option<String> {
    let input = input.trim();
    let rest = if input
        .get(..8)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("https://"))
    {
        &input[8..]
    } else {
        input
    };
    if rest.is_empty()
        || rest.contains(['\\', '\n', '\r'])
        || rest.starts_with('/')
        || rest.contains("://")
    {
        return None;
    }
    let url = format!("https://{rest}");
    let (base, frag) = match url.split_once('#') {
        Some((b, f)) => (b, Some(f)),
        None => (url.as_str(), None),
    };
    if let Some(f) = frag {
        if f.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return None;
        }
    }
    let parsed = base.parse::<ureq::http::Uri>().ok()?;
    let authority = parsed.authority()?.as_str();
    let host = parsed.host()?;
    if authority.contains('@') || host.is_empty() {
        return None;
    }
    if let Some(v6) = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
        v6.parse::<std::net::Ipv6Addr>().ok()?;
    }
    let after_host = authority.strip_prefix(host)?;
    if !after_host.is_empty() && (!after_host.starts_with(':') || parsed.port_u16().is_none()) {
        return None;
    }
    Some(url)
}

impl Tab {
    fn address_bar(&mut self, ui: &mut Ui) {
        let cancel = icon_pill(ui, "x", 32.0, false, theme::text(), "Cancel").clicked();
        let edit = ui.add_sized(
            [(ui.available_width() - 48.0).max(50.0), 32.0],
            egui::TextEdit::singleline(&mut self.address)
                .id(id().with("address"))
                .hint_text("Website address"),
        );
        if edit.changed() {
            self.invalid = false;
        }
        let submit = ui
            .add_sized([44.0, 32.0], egui::Button::new("Go"))
            .clicked()
            || (edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)));
        if submit {
            if let Some(url) = https_address(&self.address) {
                self.command = url;
                self.status_at = None;
            } else {
                self.invalid = true;
                edit.request_focus();
                return;
            }
        }
        if submit || cancel || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            edit.surrender_focus();
            self.editing = false;
            self.invalid = false;
            self.address.clear();
        }
    }

    fn refresh_status(&mut self) {
        let interval = if self.status.is_empty() {
            Duration::from_millis(250)
        } else {
            Duration::from_millis(1000)
        };
        if self.status_at.is_none_or(|t| t.elapsed() >= interval) {
            self.status = native::browser_status().unwrap_or_default();
            self.status_at = Some(Instant::now());
        }
    }

    fn navigation(&mut self, ui: &mut Ui) {
        for (icon, action, hint) in [
            ("chevron-left", "back", "Back"),
            ("chevron-right", "forward", "Forward"),
            ("home", HOME, "Home"),
        ] {
            if icon_pill(ui, icon, 32.0, false, theme::text(), hint).clicked() {
                self.command = action.into();
                self.status_at = None;
            }
        }
        self.refresh_status();
        let label = if self.status.is_empty() {
            "Loading…"
        } else {
            &self.status
        };
        if ui
            .add_sized(
                [(ui.available_width() - 36.0).max(30.0), 32.0],
                egui::Button::new(label).truncate(),
            )
            .on_hover_text("Open another site")
            .clicked()
        {
            self.editing = true;
            ui.memory_mut(|m| m.request_focus(id().with("address")));
        }
        let (icon, action, hint) = if self.status.is_empty() {
            ("player-stop", "stop", "Stop loading")
        } else {
            ("refresh", "reload", "Reload")
        };
        if icon_pill(ui, icon, 32.0, false, theme::text(), hint).clicked() {
            self.command = action.into();
            self.status_at = None;
        }
    }
}

pub(super) fn show(ui: &mut Ui) {
    // Queue Home only when the tab is created. Reopening the drawer reuses the live page.
    let mut tab = ui
        .data_mut(|d| d.remove_temp::<Tab>(id()))
        .unwrap_or_else(|| Tab {
            command: HOME.to_owned(),
            ..Default::default()
        });
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        if tab.editing {
            tab.address_bar(ui);
        } else {
            tab.navigation(ui);
        }
    });
    if tab.invalid {
        ui.label("Enter an HTTPS address.");
    }
    let rect = ui.available_rect_before_wrap().intersect(ui.clip_rect());
    if ui.is_enabled() && ui.is_visible() && ui.opacity() >= 0.99 && rect.is_positive() {
        tab.host = Some((ui.layer_id(), rect));
    }
    let poll = if tab.status.is_empty() {
        Duration::from_millis(250)
    } else {
        Duration::from_millis(1000)
    };
    ui.ctx().request_repaint_after(poll);
    ui.data_mut(|d| d.insert_temp(id(), tab));
}

// A platform view is always above egui. Hide it for popups, dialogs and
// overlapping windows so it can't capture their taps. Reuse it when uncovered.
fn page_frame(ctx: &Context, (layer, rect): (LayerId, Rect)) -> Option<[i32; 4]> {
    if egui::Popup::is_any_open(ctx)
        || ctx.memory(|m| m.top_modal_layer().is_some() || !m.areas().is_interactable(layer))
        || ctx.data(|d| d.get_temp::<bool>(Id::new("rustudio_modal_open")).unwrap_or(false))
    {
        return None;
    }
    let rect = ctx
        .layer_transform_to_global(layer)
        .map_or(rect, |t| t * rect)
        .intersect(ctx.content_rect());
    if rect.width() < 48.0 || rect.height() < 24.0 {
        return None;
    }
    let covered = ctx.memory(|m| {
        m.layer_ids().skip_while(|l| *l != layer).skip(1).any(|l| {
            m.areas().is_visible(&l)
                && m.areas().is_interactable(l)
                && m.area_rect(l.id).is_some_and(|r| {
                    let r = ctx.layer_transform_to_global(l).map_or(r, |t| t * r);
                    r.intersects(rect)
                })
        })
    });
    if covered {
        return None;
    }
    let p = ctx.pixels_per_point();
    Some([rect.min.x, rect.min.y, rect.width(), rect.height()].map(|v| (v * p).round() as i32))
}

pub(crate) fn finish_frame(ctx: &Context) {
    let Some(mut tab) = ctx.data_mut(|d| d.remove_temp::<Tab>(id())) else {
        return;
    };
    let frame = tab.host.take().and_then(|host| page_frame(ctx, host));
    if frame != tab.last_frame || (frame.is_some() && !tab.command.is_empty()) {
        if let Some(rect) = frame {
            let command = std::mem::take(&mut tab.command);
            native::update_browser(
                &serde_json::json!({"rect": rect, "command": command}).to_string(),
            );
        } else {
            native::update_browser("");
        }
        tab.last_frame = frame;
    }
    ctx.data_mut(|d| d.insert_temp(id(), tab));
}

#[cfg(all(test, not(any(target_os = "android", target_os = "ios"))))]
mod tests {
    use super::*;
    #[test]
    fn opens_google_once_and_keeps_page_across_panel_switch_and_rotation() {
        native::NAVIGATIONS.with(|log| log.borrow_mut().clear());
        use super::super::MobileDrawer;
        use crate::app::{Harness, RustudioApp};
        let _mode =
            rustudio_core::rustudio_settings::override_ui_mode_for_thread(Some(true), Some(true));
        let ctx = Context::default();
        let mut harness = Harness::test_empty();
        harness.no_plugins = true;
        harness.no_addons = true;
        let mut app = RustudioApp::new_in(&ctx, None, None, None, harness, false);

        let mut render = |drawer, size, full| {
            app.ed.mobile_ui.open_drawer = Some(drawer);
            app.ed.mobile_ui.browser_fullscreen = full;
            app.ed.mobile_ui.anims.drawer = 1.0;
            for _ in 0..5 {
                let mut out = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, size)),
                        ..Default::default()
                    },
                    |ui| {
                        app.ed.mobile_editor_ui(ui, &ctx);
                        finish_frame(&ctx);
                    },
                );
                out.textures_delta.clear();
            }
            ctx.data(|d| d.get_temp::<Tab>(id())).unwrap()
        };
        let landscape = egui::vec2(844., 390.);
        let portrait = egui::vec2(390., 844.);
        let shown = render(MobileDrawer::Browser, landscape, false);
        assert!(
            shown.command.is_empty() && shown.last_frame.is_some(),
            "no landscape page"
        );
        let hidden = render(MobileDrawer::Properties, landscape, false);
        assert!(hidden.last_frame.is_none() && hidden.command.is_empty());
        let rotated = render(MobileDrawer::Browser, portrait, false);
        assert!(
            rotated.command.is_empty() && rotated.last_frame.is_some(),
            "no portrait page"
        );
        let full = render(MobileDrawer::Browser, portrait, true);
        assert!(full.last_frame.unwrap()[3] > rotated.last_frame.unwrap()[3]);
        native::NAVIGATIONS.with(|log| assert_eq!(&*log.borrow(), &["https://www.google.com/"]));
    }

    #[test]
    fn toolbar_opens_typed_address_then_home_returns_to_google() {
        use egui::{Event, PointerButton, Pos2, RawInput};
        native::NAVIGATIONS.with(|log| log.borrow_mut().clear());
        let ctx = Context::default();
        rustudio_engine::ti::install(&ctx);
        let frame = |events| {
            let raw = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(320., 320.))),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                show(ui);
                finish_frame(&ctx);
            });
            out.textures_delta.clear();
        };
        let tap = |x| {
            let pos = egui::pos2(x, 16.);
            for pressed in [true, false] {
                frame(vec![
                    Event::PointerMoved(pos),
                    Event::PointerButton {
                        pos,
                        pressed,
                        button: PointerButton::Primary,
                        modifiers: egui::Modifiers::NONE,
                    },
                ]);
            }
        };
        frame(vec![]);
        tap(180.); // Address field
        frame(vec![]);
        frame(vec![Event::Text("example.com".into())]);
        tap(295.); // Go
        frame(vec![]);
        tap(84.); // Home
        native::NAVIGATIONS
            .with(|log| assert_eq!(&*log.borrow(), &[HOME, "https://example.com", HOME]));
    }

    #[test]
    fn addresses_require_https_and_no_credentials() {
        assert_eq!(https_address(HOME).as_deref(), Some(HOME));
        assert_eq!(
            https_address("HTTPS://Example.COM/docs").as_deref(),
            Some("https://Example.COM/docs")
        );
        assert_eq!(
            https_address(" example.com/new ").as_deref(),
            Some("https://example.com/new")
        );
        assert_eq!(https_address("[::1]").as_deref(), Some("https://[::1]"));
        assert_eq!(
            https_address("https://[::1]:8443/app").as_deref(),
            Some("https://[::1]:8443/app")
        );
        assert_eq!(
            https_address("https://create.roblox.com/docs/reference/engine/classes/Part#CFrame")
                .as_deref(),
            Some("https://create.roblox.com/docs/reference/engine/classes/Part#CFrame")
        );
        assert_eq!(
            https_address("github.com/user/repo#readme").as_deref(),
            Some("https://github.com/user/repo#readme")
        );
        for bad in [
            "",
            "javascript:alert(1)",
            "http://example.com",
            "HTTP://example.com",
            "file:///tmp/test",
            "https://x@y.com",
            "https://example.com:",
            "https://[::1]:bad",
            "https://example.com/#bad fragment",
            "a b",
        ] {
            assert_eq!(https_address(bad), None, "{bad}");
        }
    }

    #[test]
    fn non_fullscreen_browser_stays_visible_when_ime_expands_over_dock() {
        native::NAVIGATIONS.with(|log| log.borrow_mut().clear());
        use super::super::MobileDrawer;
        use crate::app::{Harness, RustudioApp};
        let _mode =
            rustudio_core::rustudio_settings::override_ui_mode_for_thread(Some(true), Some(true));
        let ctx = Context::default();
        let mut harness = Harness::test_empty();
        harness.no_plugins = true;
        harness.no_addons = true;
        let mut app = RustudioApp::new_in(&ctx, None, None, None, harness, false);
        let size = egui::vec2(844., 390.);

        // First render without Browser so Panels Dock is laid out in Order::Middle.
        for _ in 0..3 {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, size)),
                    ..Default::default()
                },
                |ui| {
                    app.ed.mobile_editor_ui(ui, &ctx);
                    finish_frame(&ctx);
                },
            );
            out.textures_delta.clear();
        }
        // Open Browser in non-fullscreen mode with simulated soft keyboard open
        // and HUD hidden (so eye-toggle is also evaluated).
        app.ed.mobile_ui.open_drawer = Some(MobileDrawer::Browser);
        app.ed.mobile_ui.browser_fullscreen = false;
        app.ed.mobile_ui.hud_hidden = true;
        app.ed.mobile_ui.anims.drawer = 1.0;
        app.ed.mobile_ui.was_ime_open = true;
        for _ in 0..4 {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, size)),
                    ..Default::default()
                },
                |ui| {
                    app.ed.mobile_editor_ui(ui, &ctx);
                    finish_frame(&ctx);
                },
            );
            out.textures_delta.clear();
        }
        let tab = ctx.data(|d| d.get_temp::<Tab>(id())).unwrap();
        assert!(
            tab.last_frame.is_some(),
            "Browser must stay visible when Panels Dock and eye toggle exist"
        );
    }
}
