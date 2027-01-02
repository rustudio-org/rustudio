//! `rustudio --build OUT PROJECT`: a script reached through a link that leaves
//! the project's repository (a Windows folder junction, a symlink elsewhere).

use std::path::Path;
use std::process::Command;

fn link_folder(target: &Path, link: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
    // (a junction: a symlink needs a privilege on Windows)
    #[cfg(windows)]
    assert!(Command::new("cmd").args(["/C", "mklink", "/J"]).arg(link).arg(target).status().unwrap().success());
}

#[test]
fn a_script_behind_a_link_is_built_when_allowed_and_warned_about_when_not() {
    let dir = std::env::temp_dir().join(format!("rustudio-project-build-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let project = dir.join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::create_dir_all(dir.join("shared")).unwrap();
    std::fs::write(dir.join("shared/Mod.luau"), "return 'shared'").unwrap();
    link_folder(&dir.join("shared"), &project.join("lib"));
    std::fs::write(
        project.join("default.project.json"),
        r#"{"name":"T","tree":{"$className":"DataModel","ReplicatedStorage":{"Mod":{"$path":"lib/Mod.luau"}}}}"#,
    )
    .unwrap();
    let settings = dir.join("settings.json");
    for allowed in [false, true] {
        std::fs::write(&settings, format!(r#"{{"project_any_path":{allowed}}}"#)).unwrap();
        let out = dir.join("out.rbxlx");
        let run = Command::new(env!("CARGO_BIN_EXE_rustudio"))
            .args(["--build".as_ref(), out.as_os_str(), project.as_os_str()])
            .env("HOME", &dir)
            .env("RUSTUDIO_SETTINGS_FILE", &settings)
            .env_remove("RUSTUDIO_PROJECT_ANY_PATH")
            .env("RUSTUDIO_NO_SESSION", "1")
            .env("RUSTUDIO_NO_STUDIO_FETCH", "1")
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&run.stderr);
        assert!(run.status.success(), "{said}");
        let built = std::fs::read_to_string(&out).unwrap();
        assert_eq!(built.contains("return 'shared'"), allowed, "{said}");
        assert_eq!(said.contains("Mod.luau") && said.contains("is outside the project's repository"), !allowed, "{said}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
