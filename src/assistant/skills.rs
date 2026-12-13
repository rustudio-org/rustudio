//! User skills for the AI Assistant, the way Studio's Assistant offers them:
//! the model sees each skill's name and description in the `load_skill` tool
//! and loads a skill's full `SKILL.md` when a task falls in its area.
//!
//! Skills live in `<data dir>/rustudio/skills/<name>/SKILL.md` (on Linux
//! `~/.local/share/rustudio/skills`), in the Agent Skills layout Studio's
//! skill import reads: YAML frontmatter with `name` and `description`, then
//! a markdown body.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use rustudio_account::assistant::ToolDefinition;
use serde_json::json;

pub const TOOL_NAME: &str = "load_skill";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Skill {
    pub name: String,
    pub description: String,
    pub path: PathBuf,
}

/// The folder skills are read from.
#[cfg(not(target_arch = "wasm32"))]
pub fn dir() -> Option<PathBuf> {
    dirs::data_local_dir().map(|d| d.join("rustudio").join("skills"))
}

#[cfg(target_arch = "wasm32")]
pub fn dir() -> Option<PathBuf> {
    None
}

/// Skill names Studio accepts: letters, numbers, underscores and dashes.
fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// `name` and `description` from the frontmatter, and the body after it.
fn parse(text: &str) -> (Option<String>, Option<String>, &str) {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let Some(rest) = text.strip_prefix("---").and_then(|r| r.strip_prefix('\n').or_else(|| r.strip_prefix("\r\n"))) else {
        return (None, None, text);
    };
    let Some(end) = rest.find("\n---") else {
        return (None, None, text);
    };
    let front = &rest[..end];
    let body = rest[end + 4..].trim_start_matches(['\r', '\n']);
    let mut name = None;
    let mut description = None;
    for line in front.lines() {
        let Some((key, value)) = line.split_once(':') else { continue };
        let value = value.trim().trim_matches(|c| c == '"' || c == '\'').to_string();
        match key.trim() {
            "name" => name = Some(value),
            "description" => description = Some(value),
            _ => {}
        }
    }
    (name, description, body)
}

/// Every skill in `root`, sorted by name. A folder without a readable
/// `SKILL.md`, or whose name is not a valid skill name, is skipped.
pub fn list_in(root: &Path) -> Vec<Skill> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut out: Vec<Skill> = entries
        .flatten()
        .filter_map(|e| {
            let path = e.path().join("SKILL.md");
            let text = std::fs::read_to_string(&path).ok()?;
            let folder = e.file_name().to_string_lossy().into_owned();
            let (name, description, _) = parse(&text);
            let name = name.filter(|n| valid_name(n)).unwrap_or(folder);
            valid_name(&name).then(|| Skill { name, description: description.unwrap_or_default(), path })
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out.dedup_by(|a, b| a.name == b.name);
    out
}

pub fn list() -> Vec<Skill> {
    dir().map(|d| list_in(&d)).unwrap_or_default()
}

/// The skills the user turned off, kept beside the skills folder (like
/// Studio's `AssistantDisabledSkills`).
fn disabled_path(root: &Path) -> PathBuf {
    root.with_file_name("skills_disabled.json")
}

pub fn disabled_in(root: &Path) -> BTreeSet<String> {
    std::fs::read_to_string(disabled_path(root))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

pub fn set_enabled_in(root: &Path, name: &str, enabled: bool) -> std::io::Result<()> {
    let mut off = disabled_in(root);
    if enabled {
        off.remove(name);
    } else {
        off.insert(name.to_string());
    }
    let path = disabled_path(root);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, serde_json::to_string_pretty(&off).unwrap_or_default())
}

pub fn disabled() -> BTreeSet<String> {
    dir().map(|d| disabled_in(&d)).unwrap_or_default()
}

pub fn set_enabled(name: &str, enabled: bool) -> std::io::Result<()> {
    match dir() {
        Some(d) => set_enabled_in(&d, name, enabled),
        None => Ok(()),
    }
}

/// The skills the assistant may load: every skill not turned off.
pub fn enabled_in(root: &Path) -> Vec<Skill> {
    let off = disabled_in(root);
    list_in(root).into_iter().filter(|s| !off.contains(&s.name)).collect()
}

pub fn enabled() -> Vec<Skill> {
    dir().map(|d| enabled_in(&d)).unwrap_or_default()
}

/// Opens the skills folder in the file manager, creating it first.
#[cfg(not(target_arch = "wasm32"))]
pub fn open_dir() -> std::io::Result<()> {
    let Some(d) = dir() else { return Ok(()) };
    std::fs::create_dir_all(&d)?;
    rustudio_core::platform::open_path(&d)
}

/// The full `SKILL.md` of the skill called `name` in `root`.
pub fn load_in(root: &Path, name: &str) -> Result<String, String> {
    if disabled_in(root).contains(name) {
        return Err(format!(
            "The user turned the \"{name}\" skill off, so it can't be loaded. If it would help, \
             tell the user and ask them to turn it on under Skills in the Assistant menu."
        ));
    }
    let skills = enabled_in(root);
    let Some(skill) = skills.iter().find(|s| s.name == name) else {
        let names: Vec<&str> = skills.iter().map(|s| s.name.as_str()).collect();
        return Err(format!("Unknown skill: \"{name}\". Available skills: {}", names.join(", ")));
    };
    std::fs::read_to_string(&skill.path).map_err(|e| format!("Could not read skill \"{name}\": {e}"))
}

pub fn load(name: &str) -> Result<String, String> {
    match dir() {
        Some(d) => load_in(&d, name),
        None => Err("Skills are not available on this platform.".into()),
    }
}

/// The `load_skill` tool, listing `skills` in its description, or `None`
/// when there are none.
pub fn tool_definition(skills: &[Skill]) -> Option<ToolDefinition> {
    if skills.is_empty() {
        return None;
    }
    let mut list = String::from("<available_skills>\n");
    for s in skills {
        list += &format!("  <skill>\n    <name>{}</name>\n    <description>{}</description>\n  </skill>\n", s.name, s.description);
    }
    list += "</available_skills>";
    let names: Vec<&str> = skills.iter().map(|s| s.name.as_str()).collect();
    Some(ToolDefinition {
        name: TOOL_NAME.into(),
        description: format!(
            "Loads one of the user's skills: step-by-step instructions for one area of work. \
             When a task falls in the area a skill describes, load it BEFORE writing code or \
             taking action, and follow it. Do not mention a skill without loading it first.\n\n{list}"
        ),
        input_schema: json!({
            "type": "object",
            "properties": {
                "skill_name": {
                    "type": "string",
                    "description": format!("The name of the skill to load. Options: {}", names.join(", ")),
                }
            },
            "required": ["skill_name"]
        }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("rustudio-skills-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    fn write(root: &Path, folder: &str, text: &str) {
        std::fs::create_dir_all(root.join(folder)).unwrap();
        std::fs::write(root.join(folder).join("SKILL.md"), text).unwrap();
    }

    #[test]
    fn lists_skills_from_frontmatter_and_loads_them() {
        let root = temp_root("list").join("skills");
        std::fs::create_dir_all(&root).unwrap();
        write(&root, "model-downloader", "---\nname: model-downloader\ndescription: Scan assets before inserting them.\n---\n# Body\n");
        write(&root, "folder-name", "# No frontmatter\n");
        write(&root, "bad", "---\nname: bad name!\ndescription: \"Quoted\"\n---\nx");
        std::fs::create_dir_all(root.join("empty")).unwrap();

        let skills = list_in(&root);
        let names: Vec<&str> = skills.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["bad", "folder-name", "model-downloader"]);
        assert_eq!(skills[0].description, "Quoted");
        assert_eq!(skills[2].description, "Scan assets before inserting them.");

        assert!(load_in(&root, "model-downloader").unwrap().contains("# Body"));
        let err = load_in(&root, "../etc").unwrap_err();
        assert!(err.contains("Unknown skill") && err.contains("model-downloader"), "{err}");

        let tool = tool_definition(&skills).unwrap();
        assert_eq!(tool.name, TOOL_NAME);
        assert!(tool.description.contains("<name>model-downloader</name>"));
        assert!(tool_definition(&[]).is_none());
        let _ = std::fs::remove_dir_all(root.parent().unwrap());
    }

    #[test]
    fn turned_off_skills_are_hidden_and_refused() {
        let root = temp_root("off").join("skills");
        std::fs::create_dir_all(&root).unwrap();
        write(&root, "a", "---\nname: a\ndescription: A.\n---\nbody a");
        write(&root, "b", "---\nname: b\ndescription: B.\n---\nbody b");

        set_enabled_in(&root, "a", false).unwrap();
        let names: Vec<String> = enabled_in(&root).into_iter().map(|s| s.name).collect();
        assert_eq!(names, ["b"]);
        assert_eq!(list_in(&root).len(), 2, "the menu still lists it");
        assert!(load_in(&root, "a").unwrap_err().contains("turned the \"a\" skill off"));
        assert_eq!(load_in(&root, "b").unwrap(), "---\nname: b\ndescription: B.\n---\nbody b");

        set_enabled_in(&root, "a", true).unwrap();
        assert_eq!(enabled_in(&root).len(), 2);
        assert!(load_in(&root, "a").is_ok());
        let _ = std::fs::remove_dir_all(root.parent().unwrap());
    }

    #[test]
    fn missing_folder_has_no_skills() {
        assert!(list_in(Path::new("/nonexistent/rustudio-skills")).is_empty());
    }
}
