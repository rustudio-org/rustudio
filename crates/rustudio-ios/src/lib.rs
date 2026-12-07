//! Static library entry point for the iOS `.ipa` bundle (`tools/ios/`).
//!
//! `tools/ios/Sources/main.m` calls `rustudio_ios_main()` directly before
//! `UIApplicationMain`; `winit 0.30` then invokes `UIApplicationMain` inside
//! `EventLoop::run_app`.

#![cfg(target_os = "ios")]

use std::ffi::c_int;

#[global_allocator]
static ALLOC: rustudio_core::profiler::alloc::CountingAlloc =
    rustudio_core::profiler::alloc::CountingAlloc;

#[no_mangle]
pub extern "C" fn rustudio_ios_main() -> c_int {
    rustudio_core::profiler::alloc::CountingAlloc::mark_installed();
    rustudio_core::profiler::set_build(option_env!("RUSTUDIO_GIT_SHA").unwrap_or(""));
    match rustudio::run() {
        Ok(()) => {
            log::info!("Rustudio iOS exited");
            0
        }
        Err(error) => {
            log::error!("Rustudio iOS startup or event loop failed: {error}");
            let mut body = format!("Rustudio could not start:\n\n{error}");
            if let Some(log_path) = rustudio_core::diagnostics::path() {
                body.push_str(&format!("\n\nDiagnostic log:\n{}", log_path.display()));
            }
            rustudio_core::ios_ffi::alert("Rustudio failed to start", &body);
            1
        }
    }
}
