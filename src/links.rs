//! Web links the app opens through egui (`Context::open_url`, hyperlink
//! widgets): taken out of every viewport's output before the windowing
//! layer sees it, and opened by `rustudio_core::platform::open_url`, which
//! checks each address and launches it without a shell.

use egui::{FullOutput, OutputCommand, PlatformOutput};

struct LinkOpener;

impl egui::Plugin for LinkOpener {
    fn debug_name(&self) -> &'static str {
        "rustudio_links"
    }

    // (runs at the end of every pass, the main window's and each other
    // viewport's)
    fn output_hook(&mut self, _ctx: &egui::Context, output: &mut FullOutput) {
        for url in take_open_urls(&mut output.platform_output) {
            if let Err(e) = rustudio_core::platform::open_url(&url) {
                log::warn!("not opening {url:?}: {e}");
            }
        }
    }
}

/// Makes `ctx`'s links open through `platform::open_url` (once per context).
pub fn install(ctx: &egui::Context) {
    ctx.add_plugin(LinkOpener);
}

/// The addresses of `out`'s OpenUrl commands, taken out of it.
fn take_open_urls(out: &mut PlatformOutput) -> Vec<String> {
    let mut urls = Vec::new();
    out.commands.retain(|c| match c {
        OutputCommand::OpenUrl(u) => {
            urls.push(u.url.clone());
            false
        }
        _ => true,
    });
    urls
}

#[cfg(test)]
mod tests {
    use super::*;

    /// No OpenUrl command reaches the backend from any viewport; the other
    /// commands pass. (The addresses here are ones `open_url` refuses, so
    /// nothing is launched.)
    #[test]
    fn links_never_reach_the_backend() {
        let ctx = egui::Context::default();
        install(&ctx);
        for viewport_id in [egui::ViewportId::ROOT, egui::ViewportId::from_hash_of("a tool window")] {
            let input = egui::RawInput {
                viewport_id,
                viewports: std::iter::once((viewport_id, egui::ViewportInfo::default())).collect(),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                ui.ctx().open_url(egui::OpenUrl::new_tab(r#"https://x/" & calc & ""#));
                ui.ctx().open_url(egui::OpenUrl::same_tab("javascript:alert(1)"));
                ui.ctx().copy_text("kept".into());
            });
            let cmds = &out.platform_output.commands;
            assert!(!cmds.iter().any(|c| matches!(c, OutputCommand::OpenUrl(_))), "{viewport_id:?}: {cmds:?}");
            assert!(cmds.iter().any(|c| matches!(c, OutputCommand::CopyText(t) if t == "kept")), "{cmds:?}");
            out.textures_delta.clear();
        }
    }

    /// Every link rustudio opens today passes `open_url`'s check unchanged
    /// (query `&`s included), so it still opens.
    #[test]
    fn todays_links_still_open() {
        use rustudio_account::game_settings::creator_hub as hub;
        use rustudio_core::platform::web_url;
        let mut links: Vec<String> = [
            rustudio_account::quick_login::CONFIRM_URL,
            crate::assistant::byok::LOWER_INFERENCE_REFERRAL_URL,
            "https://github.com/crosire/reshade-shaders",
            "https://reshade.me",
            "https://create.roblox.com/docs",
            "https://create.roblox.com/docs/tutorials",
            "https://devforum.roblox.com",
            "https://devforum.roblox.com/c/updates/announcements",
            "https://create.roblox.com/docs/studio/explorer#search-methods",
            "https://create.roblox.com/store/saved",
            "https://developer.roblox.com/articles/chat-with-avatars-audio",
            "https://help.roblox.com/hc/articles/115004647846-Roblox-Terms-of-Use",
            "https://www.roblox.com/my/account#!/info",
            "https://github.com/rustudio-org/rustudio/releases",
            "https://create.roblox.com/docs/reference/engine/classes/Part",
            "https://create.roblox.com/dashboard/creations/experiences/900/collaboration",
            "https://www.roblox.com/games/123",
            "https://www.roblox.com/groups/5",
            "https://www.roblox.com/users/5/profile",
            "https://create.roblox.com/dashboard/creations/store/77/configure",
            "https://www.roblox.com/games/1?a=1&b=2",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        links.extend(rustudio_core::beta::REGISTRY.iter().map(|f| f.docs_url.to_string()));
        for f in [hub::configure, hub::access, hub::questionnaire, hub::places, hub::developer_products, hub::passes,
            hub::subscriptions, hub::monetization, hub::private_servers, hub::badges, hub::localization,
            hub::collaborators, hub::secrets]
        {
            links.push(f(900));
        }
        for kind in crate::toolbox::categories::Kind::ALL {
            links.push(crate::toolbox::api::store_url(77, kind));
        }
        links.push(crate::toolbox::api::report_url(77));
        for page in ["API:Class/Part", "API:Class/Part/Size", "API:Enum/Material", "studio/explorer", "https://example.com/a?b=1&c=2"] {
            links.push(crate::plugin_host::api::studio::wiki_url(page));
        }
        for l in links {
            assert_eq!(web_url(&l).map(|u| u.as_str().trim_end_matches('/').to_string()), Ok(l.trim_end_matches('/').to_string()), "{l}");
        }
    }

    #[test]
    fn open_urls_are_taken_in_order() {
        let mut out = PlatformOutput::default();
        out.commands.push(OutputCommand::OpenUrl(egui::OpenUrl::new_tab("https://www.roblox.com/games/1?a=1&b=2")));
        out.commands.push(OutputCommand::CopyText("x".into()));
        out.commands.push(OutputCommand::OpenUrl(egui::OpenUrl::new_tab("https://create.roblox.com/docs")));
        assert_eq!(
            take_open_urls(&mut out),
            vec!["https://www.roblox.com/games/1?a=1&b=2".to_string(), "https://create.roblox.com/docs".to_string()]
        );
        assert_eq!(out.commands.len(), 1);
    }
}
