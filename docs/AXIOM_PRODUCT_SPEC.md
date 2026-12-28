# Axiom Studio — Product & UI Specification

This document records the product decisions and requirements for the Axiom Studio fork of Rustudio. It is a specification and implementation checklist; items are not considered implemented merely because they appear here.

## Product identity

- Product name: **Axiom Studio**
- Repository: https://github.com/bochazard/Axiom-Studios
- Upstream project: https://github.com/rustudio-org/rustudio
- Keep clear fork attribution and preserve all upstream copyright notices and the GPL-3.0 license obligations.
- Visual direction: professional dark interface, deep navy/charcoal surfaces, restrained electric-blue accent, high-contrast readable text.
- Avoid a bright/glowing overload, playful styling, emoji-based icons, oversized cards, stretched controls, and desktop-first layouts.

## Supported form factors and orientation

Axiom Studio must support **both portrait and landscape**. Neither orientation is optional.

- Detect the available viewport/orientation and reflow the interface; do not simply scale or stretch the portrait layout.
- Preserve the same features and user data in both orientations.
- Portrait is a compact, touch-first phone layout.
- Landscape is a genuinely reorganized wide layout with more simultaneous workspace regions.
- Handle rotation while the app is open without losing the active project, editor state, selected tab, browser page, AI conversation, or panel state.
- Respect Android system bars, display cutouts, safe insets, and the on-screen keyboard.
- Keep scrolling inside the intended content region so tabs, navigation, and toolbars do not become trapped outside the viewport.
- Use compact cards and controls with sensible maximum widths/heights; text must wrap or ellipsize rather than stretch the whole layout.

## Main interface

Build on the existing Rustudio editor and its working systems. Do not replace the editor with a mock interface or create duplicate versions of existing tools.

Required main areas:
1. **Home / Dashboard** — branded Axiom landing screen, recent projects/places, create/open actions, and useful quick actions.
2. **Projects** — recent and available projects with compact cards, search/filter, and clear open actions.
3. **Editor** — retain the actual Roblox Studio editing workflow, viewport, Explorer, Properties, Output, toolbox and existing editor capabilities.
4. **Browser** — a dedicated browser workspace/tab using the existing browser/WebView bridge where supported. Keep navigation controls and address input usable on phones. Do not label a limited WebView as a full Chrome implementation.
5. **AI Providers** — a dedicated assistant workspace with provider/model selection, conversation history, streaming responses, and tool/MCP access. Use the existing assistant implementation rather than duplicating it.
6. **Settings** — organized, scrollable settings with clear account, appearance, editor, browser, AI/provider, MCP, and application sections as supported by the codebase.

### Landscape composition targets

- **Home:** persistent compact navigation rail on the left; main content and recent projects in the center; quick actions/status in a right-side column where width permits.
- **Projects:** two- or three-column compact project grid depending on available width, with search and filters kept visible.
- **Editor:** editor viewport receives the largest central area; Explorer and Properties dock as side panels; Output/Console docks below or in a collapsible lower panel. Keep panels resizable/collapsible and avoid covering the viewport by default.
- **Browser:** full-width content area with a compact top navigation/address bar and optional side panel for tabs/bookmarks when those features exist.
- **AI Providers:** conversation occupies the main area; provider/model controls and context/tools occupy a compact side panel. On narrower landscape widths, collapse the side panel without hiding the conversation.
- **Settings:** two-column settings layout with category navigation and a scrollable detail pane.

### Portrait composition targets

- Use compact top bars and touch-sized actions without wasting vertical space.
- Keep primary navigation reachable and prevent bottom navigation from overlapping scroll content.
- Stack secondary panels and expose them through clear tabs/drawers.
- The editor should prioritize the viewport and provide a compact, accessible way to switch Explorer, Properties, Output, Browser, and AI panels.
- All forms and provider controls must fit narrow screens without horizontal overflow.

## AI and OpenCode

- Provide an **OpenCode integration**, not a superficial chatbot imitation.
- OpenCode reference: https://opencode.ai/ and https://github.com/anomalyco/opencode
- Investigate a real integration path compatible with the Android runtime and Axiom's existing architecture before wiring UI.
- Do not require an Axiom account merely to open or use the local interface.
- Be explicit that model access may require a provider login/API key or a locally hosted model. Open-source software does not make every hosted model unlimited or free.
- Preserve the existing assistant's supported providers and capabilities (including Anthropic/Claude, OpenAI, Gemini, custom OpenAI-compatible providers, and existing Roblox assistant support where available).
- Provider selection, model selection, conversation history, streaming, and MCP tools must remain functional.
- Never show a provider as connected unless a real connection has been verified. No fake provider cards, fake status indicators, or placeholder buttons.

## Browser and MCP

- Reuse the current browser bridge and MCP architecture where possible.
- Inspect Android native WebView behavior and the current MCP lifecycle before adding capabilities.
- Show clear connection states and actionable errors. A reconnect action must actually reconnect.
- Do not claim full Chrome features (tabs, downloads, bookmarks, extensions, etc.) unless implemented and tested.

## Interaction and visual quality

- Every visible button must perform its stated action; remove or disable unavailable actions rather than shipping fake controls.
- Use consistent rounded corners, restrained borders, compact spacing, clear typography, and accessible contrast.
- Avoid oversized cards, stretched text/buttons, excessive empty space, excessive gradients, and decorative emoji.
- Use subtle transitions for navigation, panel opening/closing, and orientation changes. Motion must not block interaction and should respect reduced-motion settings where available.
- Maintain a clear hierarchy: page title, primary action, content, secondary actions.
- Use native scrolling in the correct content container. Do not let a tab or navigation bar become part of an oversized scrolling card.

## Engineering and release requirements

- Preserve the existing Roblox editor, rendering, scripting, account, cloud, and project workflows.
- Audit existing implementations before adding new ones; extend rather than duplicate.
- Before changing Android application ID/package, update and verify the manifest, Java package path, JNI symbol names, Gradle/build scripts, deep links, and storage identifiers as one coordinated migration. Do not do a manifest-only rename.
- Before distributing Axiom builds, inspect and migrate hardcoded Rustudio update feeds, app labels, user-agent strings, and release metadata deliberately. Do not use blind global replacement.
- Keep upstream licensing and third-party notices intact.
- Run formatting, relevant Rust tests, Android build/CI, and smoke tests for portrait, landscape, rotation, editor panels, browser, AI providers, and MCP before calling a feature complete.
- Record any feature that cannot be tested on Android as unverified instead of claiming success.

## Delivery order

1. Audit current UI entry points, responsive layout code, Android activity/WebView implementation, package/JNI/build pipeline, updater, assistant/provider architecture, and MCP lifecycle.
2. Implement and verify responsive portrait/landscape behavior in the existing UI.
3. Refine the six primary areas (Home, Projects, Editor, Browser, AI Providers, Settings) using existing functionality.
4. Integrate OpenCode through a verified Android-compatible path.
5. Update branding, application metadata, updater feeds, icons, and release workflow after the runtime changes are stable.
6. Build and test Android artifacts in both orientations; document known limitations honestly.
