//! What tests see of the machine they run on. A test binary that calls
//! [`isolate_tests!`](crate::isolate_tests) at its crate root has an empty
//! home of its own instead of the user's: no settings, no asset cache and no
//! Roblox Studio install, so a test does the same work on every machine.
//! `RUSTUDIO_TEST_REAL_FILES=1` runs the tests with the user's files.
//! (The network stays on: Play tests download the default animations.)
//!
//! The app never calls any of this: [`home`] stays None there.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Set to 1, tests use the user's own files.
pub const REAL_FILES: &str = "RUSTUDIO_TEST_REAL_FILES";

static HOME: OnceLock<PathBuf> = OnceLock::new();

/// The home folder of an isolated test binary (made by whoever writes to it);
/// None in the app.
pub(crate) fn home() -> Option<&'static Path> {
    HOME.get().map(PathBuf::as_path)
}

/// Keeps the user's files from the tests of the crate that calls it. One line
/// at the crate root, under `#[cfg(test)]` in a library:
/// `rustudio_core::isolate_tests!();`. It runs before `main`, so it holds for
/// every test, whichever starts first.
#[macro_export]
macro_rules! isolate_tests {
    () => {
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        #[used]
        #[cfg_attr(target_os = "linux", link_section = ".init_array")]
        #[cfg_attr(target_os = "macos", link_section = "__DATA,__mod_init_func,mod_init_funcs")]
        #[cfg_attr(windows, link_section = ".CRT$XCU")]
        static ISOLATE_TESTS: extern "C" fn() = $crate::test_files::isolate;
    };
}

/// What [`isolate_tests!`](crate::isolate_tests) runs.
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
pub extern "C" fn isolate() {
    /// Variables that lead to the user's files. (A test may still set them
    /// for itself: they are taken away before the first test starts.)
    const USER_FILES: [&str; 6] = [
        "RUSTUDIO_STUDIO_DIR",
        "RUSTUDIO_CONTENT_DIR",
        "RUSTUDIO_BUILTIN_PLUGINS_DIR",
        "RUSTUDIO_CACHE_DIR",
        "RUSTUDIO_LOCAL_ASSETS",
        "RUSTUDIO_SETTINGS_FILE",
    ];
    /// Switches against what an app that finds an empty home does: download
    /// Studio, ask for updates, look in the keyring.
    const OFF: [&str; 3] = ["RUSTUDIO_NO_STUDIO_FETCH", "RUSTUDIO_NO_UPDATE_CHECK", "RUSTUDIO_NO_KEYRING"];
    unsafe extern "C" {
        fn atexit(f: extern "C" fn()) -> std::ffi::c_int;
    }
    extern "C" fn remove_home() {
        if let Some(home) = home() {
            let _ = std::fs::remove_dir_all(home);
        }
    }
    if std::env::var_os(REAL_FILES).is_some_and(|v| v == "1") {
        return;
    }
    for var in USER_FILES {
        std::env::remove_var(var);
    }
    for var in OFF {
        std::env::set_var(var, "1");
    }
    let own = std::env::temp_dir().join(format!("rustudio-tests-{}", std::process::id()));
    // The `dirs` crate and other processes read these. (paths.rs asks `home`.)
    #[cfg(unix)]
    {
        // GPU drivers keep their shader cache: a new one takes long to fill.
        if let (Some(user), None) = (std::env::var_os("HOME"), std::env::var_os("XDG_CACHE_HOME")) {
            std::env::set_var("XDG_CACHE_HOME", Path::new(&user).join(".cache"));
        }
        for var in ["XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_STATE_HOME"] {
            std::env::remove_var(var);
        }
        std::env::set_var("HOME", &own);
    }
    let _ = HOME.set(own);
    // SAFETY: `remove_home` is never unloaded.
    unsafe { atexit(remove_home) };
}

/// Runs the calling test, `test` by its full name, again in a process of its
/// own, for what a process sets once (Luau's flags). True in that process,
/// where the test goes on; false in the first one, after it passed there.
pub fn own_process(test: &str) -> bool {
    const TEST: &str = "RUSTUDIO_TEST_OWN_PROCESS";
    if std::env::var_os(TEST).is_some_and(|v| v == test) {
        return true;
    }
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--nocapture"])
        .env(TEST, test)
        .env_remove(REAL_FILES)
        .output()
        .unwrap();
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success(), "{test} failed in its own process ({}):\n{text}", out.status);
    assert!(text.contains("1 passed"), "{test} did not run in its own process:\n{text}");
    false
}

/// Turns a beta feature on as the user's saved choice does, in the test's own
/// home. The app reads the choices once, so this goes before all else in a
/// process of the test's own ([`own_process`]).
pub fn turn_on_beta(feature: &crate::beta::Feature) {
    assert!(home().is_some(), "the user's own choices stay as they are");
    let dir = crate::paths::config().join("rustudio");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("beta_features.json"), format!(r#"{{"features":{{"{}":true}}}}"#, feature.id)).unwrap();
    assert!(crate::beta::enabled(feature), "the choices were read before");
}

/// Says that the running test leaves something out because this run has no
/// `needs`. (Straight to stderr: the harness shows what a test prints only
/// when it fails.)
pub fn skip(needs: &str) {
    use std::io::Write;
    let thread = std::thread::current();
    let name = thread.name().unwrap_or("a test");
    // (one write, so that lines of tests running at once don't mix)
    let line = format!("SKIPPED {name}: needs {needs} ({REAL_FILES}=1 lets tests use this machine's files)\n");
    let _ = std::io::stderr().write_all(line.as_bytes());
}

/// Whether the running test has a Studio install to read; says so if not.
pub fn has_studio() -> bool {
    let found = crate::default_scripts::studio_dir().is_some();
    if !found {
        skip("a Roblox Studio install");
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tests_have_no_files_of_the_user() {
        if std::env::var_os(REAL_FILES).is_some_and(|v| v == "1") {
            return;
        }
        let own = home().expect("isolated");
        assert!(own.starts_with(std::env::temp_dir()));
        use crate::paths;
        for dir in [paths::home(), paths::data(), paths::config(), paths::state(), paths::cache(), paths::pictures()] {
            assert!(dir.starts_with(own), "{}", dir.display());
        }
    }
}
