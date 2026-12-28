# Axiom Studio editor integrations

This document records the implementation contract for the in-editor Browser and OpenCode panels. The existing Rustudio editor shell and menu are intentionally unchanged.

## Existing browser implementation

The fork already contains a native mobile browser implementation:

- `src/mobile_ui/browser.rs` owns the egui toolbar, address entry, navigation commands, viewport placement, and frame lifecycle.
- `tools/android/java/io/github/rippelz/rustudio/BrowserPanel.java` hosts the Android WebView in a native overlay because Android NativeActivity's input queue cannot reliably deliver WebView touch input.
- `tools/ios/Sources/BrowserPanel.swift` is the corresponding iOS host.
- `RustudioActivity` and the Android JNI bridge carry browser frame updates from Rust to the native view.

The current browser is exposed through the mobile drawer. It is not yet a general dockable desktop browser panel. Do not create a second Android WebView implementation: reuse the existing native host and lifecycle.

## Browser panel target

1. Add a dockable Browser tab to the existing `egui_dock` panel system.
2. Reuse the current toolbar, URL validation, navigation, and native WebView host.
3. Make the native page rectangle follow the docked panel's actual clipped content rectangle, including resize, split, pop-out, hide/show, and rotation.
4. Keep the native page hidden whenever a popup, modal, or overlapping panel covers it.
5. Provide a desktop embedded browser host. Do not silently open URLs in an external browser as a substitute.
6. Keep portrait and landscape usable on Android; preserve the current editor layout and menu.

## OpenCode panel target

OpenCode must run as a real coding agent connected to the currently opened project, not as an iframe or a decorative chat panel.

- Add a dockable OpenCode tab to the existing panel system.
- Start and supervise the OpenCode server process locally where the target platform supports it.
- Connect the panel to the server's documented HTTP/SSE interface.
- Scope project access to the currently opened project directory and preserve the user's existing project files.
- Provide explicit process status, connection errors, cancellation, and server shutdown handling.
- Do not bundle API keys, write credentials to source, or claim ChatGPT subscription access without the provider's supported OAuth flow.
- Use OpenCode's OpenAI provider sign-in flow when supported by the installed OpenCode version. Explain plan eligibility and any separate API billing before enabling the provider.

## Platform constraints

- Android: the existing WebView host is native Java. OpenCode's server runtime must be validated for Android/ARM64 before promising an on-device process. If it cannot run reliably, use a documented local companion/remote endpoint rather than a fake embedded UI.
- Desktop: provide a real embedded browser host and a supported OpenCode runtime.
- iOS: retain the existing native browser host; validate OpenCode runtime availability separately.

## Acceptance checks

- Browser can be docked, resized, hidden, restored, and moved between editor layouts without covering the viewport or intercepting unrelated UI.
- Browser navigation, back, forward, reload, and address entry work.
- Browser works in portrait and landscape on Android.
- OpenCode can read and edit files only in the active project, and edits are visible in the editor.
- ChatGPT authentication is completed through the supported OpenCode provider flow; no key is hardcoded.
- The original menu and existing editor workflows remain unchanged.
- Run formatting, unit tests, desktop build, and Android ARM64 build before calling the integration complete.
