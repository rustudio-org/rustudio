//! MCP tools the user writes: `<data>/rustudio/mcp-tools/<name>.json` with
//! `<name>.luau` beside it. Read on each use, so no rebuild or restart. A call
//! becomes a `run_luau` call, so its group switch and confirmation apply.

use std::path::{Path, PathBuf};

use serde_json::{json, Value as J};

use super::server::Job;

fn dir() -> Option<PathBuf> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        Some(rustudio_core::paths::data().join("rustudio").join("mcp-tools"))
    }
    #[cfg(target_arch = "wasm32")]
    {
        None
    }
}

fn valid_name(n: &str) -> bool {
    !n.is_empty() && n.len() <= 64 && n.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
}

/// The definition and code of one tool; None if missing or broken. A
/// built-in tool's name is never taken over.
fn load(dir: &Path, name: &str) -> Option<(J, String)> {
    if !valid_name(name) || super::tools::find(name).is_some() {
        return None;
    }
    let def: J = serde_json::from_str(&std::fs::read_to_string(dir.join(format!("{name}.json"))).ok()?).ok()?;
    let code = std::fs::read_to_string(dir.join(format!("{name}.luau"))).ok()?;
    def.is_object().then_some((def, code))
}

pub fn exists(name: &str) -> bool {
    super::tools::find(name).is_some() || dir().is_some_and(|d| load(&d, name).is_some())
}

/// The built-in `tools/list` entries followed by the user's.
pub fn list_all() -> Vec<J> {
    let mut tools = super::tools::list();
    if let Some(d) = dir() {
        tools.extend(list_in(&d));
    }
    tools
}

fn list_in(dir: &Path) -> Vec<J> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut names: Vec<String> = entries
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.strip_suffix(".json").map(str::to_owned))
        .collect();
    names.sort();
    names
        .iter()
        .filter_map(|name| {
            let (def, _) = load(dir, name)?;
            let mut schema = json!({ "type": "object", "properties": {} });
            for (from, to) in [("properties", "properties"), ("required", "required")] {
                if let Some(v) = def.get(from) {
                    schema[to] = v.clone();
                }
            }
            Some(json!({
                "name": name,
                "description": format!("[custom] {}", def["description"].as_str().unwrap_or("")),
                "inputSchema": schema,
                "annotations": { "readOnlyHint": false, "destructiveHint": true },
            }))
        })
        .collect()
}

/// Writes a tool's two files, replacing one of the same name.
pub(super) fn save(a: &J) -> Result<String, String> {
    let d = dir().ok_or("Custom tools aren't available on this platform.")?;
    save_in(&d, a)
}

fn save_in(dir: &Path, a: &J) -> Result<String, String> {
    let name = a["name"].as_str().ok_or("missing \"name\" (a string)")?;
    if !valid_name(name) {
        return Err("\"name\" takes letters, digits, _ and - (at most 64)".into());
    }
    if super::tools::find(name).is_some() {
        return Err(format!("{name} is a built-in tool"));
    }
    let description = a["description"].as_str().ok_or("missing \"description\" (a string)")?;
    let code = a["code"].as_str().ok_or("missing \"code\" (a string)")?;
    let mut def = json!({ "description": description });
    for key in ["properties", "required"] {
        if let Some(v) = a.get(key) {
            def[key] = v.clone();
        }
    }
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    std::fs::write(dir.join(format!("{name}.luau")), code).map_err(|e| e.to_string())?;
    std::fs::write(dir.join(format!("{name}.json")), def.to_string()).map_err(|e| e.to_string())?;
    Ok(format!("Saved tool {name}. Reconnect the MCP client if it doesn't list it yet."))
}

/// The `run_luau` arguments for a call to a user's tool; None if it isn't one.
pub fn resolve(name: &str, args: &J) -> Option<J> {
    resolve_in(&dir()?, name, args)
}

fn resolve_in(dir: &Path, name: &str, args: &J) -> Option<J> {
    let (def, code) = load(dir, name)?;
    let args = if args.is_object() { args.to_string() } else { "{}".into() };
    // A long-bracket level the arguments can't close early.
    let mut eq = String::new();
    while format!("{args}]").contains(&format!("]{eq}]")) {
        eq.push('=');
    }
    let code = format!("local args = game:GetService(\"HttpService\"):JSONDecode([{eq}[{args}]{eq}]) {code}");
    let mut run = json!({ "code": code });
    for key in ["target", "timeout"] {
        if let Some(v) = def.get(key) {
            run[key] = v.clone();
        }
    }
    Some(run)
}

/// Turns a call to a user's tool into the `run_luau` call that runs it.
pub(super) fn expand(job: &mut Job) {
    if let Some(run) = resolve(&job.tool, &job.args) {
        job.tool = "run_luau".into();
        job.args = run;
    }
}
