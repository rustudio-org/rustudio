//! `rustudio ctl TOOL [key=value …]`: one MCP tool call from a shell. It is
//! the stdio bridge (bridge.rs) for a caller without an MCP client: a script,
//! or an agent that would rather look up one tool than load the whole
//! catalogue. It opens no window of its own.
//!
//! The arguments are checked against the tool's schema before anything is
//! sent, as a window ignores an argument it doesn't know. Text goes to
//! stdout, a picture to a file whose path is printed, errors to stderr.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value as J};

use super::bridge::Bridge;
use super::tools;

const USAGE: &str = "\
rustudio ctl: call a tool of an open rustudio window (MCP must be on there:
the MCP button in the top bar, or start rustudio with RUSTUDIO_MCP=1)

usage: rustudio ctl [--pid PID] [--json] [--out FILE] TOOL [key=value …]
       rustudio ctl tools [WORD]   the tools, or those that mention WORD
       rustudio ctl help TOOL      what a tool does and its arguments
       rustudio ctl windows        the open windows with MCP on

  key=value    a text argument is taken as it is, any other as JSON
  key=@FILE    the value is read from FILE (key=@- from stdin)
  '{…}'        arguments as one JSON object (- reads it from stdin)
  --pid PID    which window, when several are open
  --out FILE   where a returned picture goes (default: a new file in the
               temp folder); a second one goes to FILE with -1 in its name
  --json       print the whole MCP result instead of its text

exit status: 0 done, 1 the tool or the connection failed, 2 wrong usage

  rustudio ctl get_tree path=Workspace depth=2
  rustudio ctl run_luau code=@probe.luau target=server
  rustudio ctl screenshot --out view.png
";

/// A wrong command line (exit status 2).
type Usage<T> = Result<T, String>;

#[derive(Debug, Default, PartialEq)]
struct Call {
    pid: Option<u64>,
    json: bool,
    out: Option<PathBuf>,
    words: Vec<String>,
}

fn parse(argv: &[String]) -> Usage<Call> {
    let mut call = Call::default();
    let mut it = argv.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--json" => call.json = true,
            "--pid" => {
                let v = it.next().ok_or("--pid needs a number")?;
                call.pid = Some(v.parse().map_err(|_| format!("--pid: {v:?} isn't a number"))?);
            }
            "--out" => call.out = Some(PathBuf::from(it.next().ok_or("--out needs a file")?)),
            "-h" | "--help" => call.words.insert(0, "help".into()),
            _ if a.starts_with("--") => return Err(format!("unknown option {a}")),
            _ => call.words.push(a.clone()),
        }
    }
    Ok(call)
}

fn read(from: &str) -> Usage<String> {
    if from == "-" {
        let mut s = String::new();
        std::io::stdin().read_to_string(&mut s).map_err(|e| format!("stdin: {e}"))?;
        return Ok(s);
    }
    std::fs::read_to_string(from).map_err(|e| format!("{from}: {e}"))
}

/// The JSON types a property's schema allows; none for an enum, whose
/// values are all text.
fn types(schema: &J) -> Vec<&str> {
    match &schema["type"] {
        J::String(t) => vec![t],
        J::Array(a) => a.iter().filter_map(J::as_str).collect(),
        _ => Vec::new(),
    }
}

fn is_type(v: &J, t: &str) -> bool {
    match t {
        "string" => v.is_string(),
        "integer" => v.is_i64() || v.is_u64(),
        "number" => v.is_number(),
        "boolean" => v.is_boolean(),
        "array" => v.is_array(),
        "object" => v.is_object(),
        _ => true,
    }
}

fn check(key: &str, v: &J, schema: &J) -> Usage<()> {
    if let Some(allowed) = schema["enum"].as_array() {
        if !allowed.contains(v) {
            let list: Vec<&str> = allowed.iter().filter_map(J::as_str).collect();
            return Err(format!("{key} must be one of: {}", list.join(", ")));
        }
    }
    let types = types(schema);
    if !types.is_empty() && !types.iter().any(|t| is_type(v, t)) {
        return Err(format!("{key} must be {}, not {v}", types.join(" or ")));
    }
    Ok(())
}

/// The value of `key=text`: text where the schema takes text only, else JSON
/// (falling back to text where that is allowed too).
fn value(key: &str, text: &str, schema: &J) -> Usage<J> {
    let types = types(schema);
    let text_ok = types.is_empty() || types.contains(&"string");
    if text_ok && types.len() <= 1 {
        return Ok(J::String(text.into()));
    }
    match serde_json::from_str(text) {
        Ok(v) => Ok(v),
        Err(_) if text_ok => Ok(J::String(text.into())),
        Err(e) => Err(format!("{key} must be {} as JSON, not {text:?} ({e})", types.join(" or "))),
    }
}

/// The arguments of one call, checked against the tool's input schema.
fn arguments(tool: &J, words: &[String]) -> Usage<J> {
    let name = tool["name"].as_str().unwrap_or("?");
    let empty = Map::new();
    let props = tool["inputSchema"]["properties"].as_object().unwrap_or(&empty);
    let known = |key: &str| -> Usage<&J> {
        props.get(key).ok_or_else(|| match props.len() {
            0 => format!("{name} takes no arguments, got {key:?}"),
            _ => format!("{name} has no argument {key:?}; it takes: {}", props.keys().cloned().collect::<Vec<_>>().join(", ")),
        })
    };
    let mut args = Map::new();
    for w in words {
        if w == "-" || w.starts_with('{') {
            let text = if w == "-" { read("-")? } else { w.clone() };
            let J::Object(o) = serde_json::from_str(&text).map_err(|e| format!("the arguments aren't JSON: {e}"))? else {
                return Err("the arguments must be one JSON object".into());
            };
            args.extend(o);
            continue;
        }
        let (key, v) = w.split_once('=').ok_or_else(|| format!("{w:?} isn't key=value (rustudio ctl help {name} lists the arguments)"))?;
        let schema = known(key)?;
        let v = match v.strip_prefix('@') {
            Some(from) => value(key, &read(from)?, schema)?,
            None => value(key, v, schema)?,
        };
        args.insert(key.into(), v);
    }
    for (key, v) in &args {
        check(key, v, known(key)?)?;
    }
    for key in tool["inputSchema"]["required"].as_array().into_iter().flatten().filter_map(J::as_str) {
        if !args.contains_key(key) {
            return Err(format!("{name} needs {key}= (rustudio ctl help {name})"));
        }
    }
    Ok(J::Object(args))
}

/// The start of a description, for the list: its first sentence, cut short.
fn summary(description: &str) -> String {
    const MAX: usize = 110;
    let first = description.split_inclusive(". ").next().unwrap_or("").trim_end();
    match first.char_indices().nth(MAX) {
        Some((i, _)) => format!("{}…", first[..i].trim_end()),
        None => first.into(),
    }
}

fn list(word: Option<&String>) -> String {
    let word = word.map(|w| w.to_lowercase()).unwrap_or_default();
    let mut out = String::new();
    for t in tools::list() {
        let (name, desc) = (t["name"].as_str().unwrap_or(""), t["description"].as_str().unwrap_or(""));
        if name.contains(&word) || desc.to_lowercase().contains(&word) {
            out += &format!("{name:<28} {}\n", summary(desc));
        }
    }
    out
}

fn describe(tool: &J) -> String {
    let required: Vec<&str> = tool["inputSchema"]["required"].as_array().into_iter().flatten().filter_map(J::as_str).collect();
    let mut out = format!("{}\n\n{}\n", tool["name"].as_str().unwrap_or(""), tool["description"].as_str().unwrap_or(""));
    for (key, p) in tool["inputSchema"]["properties"].as_object().into_iter().flatten() {
        let kind = match p["enum"].as_array() {
            Some(e) => e.iter().filter_map(J::as_str).collect::<Vec<_>>().join("|"),
            None => types(p).join("|"),
        };
        let need = if required.contains(&key.as_str()) { ", required" } else { "" };
        out += &format!("\n  {key} ({kind}{need})");
        if let Some(d) = p["description"].as_str() {
            out += &format!(": {d}");
        }
    }
    out.trim_end().to_string() + "\n"
}

fn find(name: &str) -> Usage<J> {
    tools::list()
        .into_iter()
        .find(|t| t["name"] == name)
        .ok_or_else(|| format!("no tool {name:?} (rustudio ctl tools lists them)"))
}

fn save_picture(data: &str, to: Option<&Path>, n: usize) -> Result<PathBuf, String> {
    let bytes = rustudio_core::asset_import::decode_base64(data).ok_or("the picture isn't base64")?;
    let path = match to {
        Some(p) if n == 0 => p.to_path_buf(),
        Some(p) => {
            let mut name = p.file_stem().unwrap_or_default().to_os_string();
            name.push(format!("-{n}"));
            let ext = p.extension().unwrap_or("png".as_ref());
            p.with_file_name(name).with_extension(ext)
        }
        None => std::env::temp_dir().join(format!("rustudio-ctl-{}-{n}.png", std::process::id())),
    };
    std::fs::write(&path, bytes).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(path)
}

/// Text on stdout; a reader that stops early (`| head`) is no error.
fn say(text: &str) {
    let _ = std::io::stdout().write_all(text.as_bytes());
}

/// Prints a tool's result; the exit status.
fn show(result: &J, call: &Call) -> i32 {
    let failed = result["isError"] == true;
    if call.json {
        say(&format!("{result}\n"));
        return failed.into();
    }
    let mut pictures = 0;
    for c in result["content"].as_array().into_iter().flatten() {
        if let Some(t) = c["text"].as_str() {
            if failed {
                eprintln!("{t}");
            } else {
                say(&format!("{t}\n"));
            }
        } else if let Some(data) = c["data"].as_str() {
            let n = pictures;
            pictures += 1;
            match save_picture(data, call.out.as_deref(), n) {
                Ok(p) => say(&format!("{}\n", p.display())),
                Err(e) => {
                    eprintln!("{e}");
                    return 1;
                }
            }
        }
    }
    failed.into()
}

fn execute(argv: &[String]) -> Usage<i32> {
    let call = parse(argv)?;
    let Some((name, rest)) = call.words.split_first() else {
        say(USAGE);
        return Ok(0);
    };
    let (name, args) = match name.as_str() {
        "help" => {
            match rest.first() {
                Some(t) => say(&describe(&find(t)?)),
                None => say(USAGE),
            }
            return Ok(0);
        }
        "tools" => {
            say(&list(rest.first()));
            return Ok(0);
        }
        "windows" => ("rustudio_windows", json!({})),
        name => (name, arguments(&find(name)?, rest)?),
    };
    Ok(show(&Bridge::new(call.pid).call(name, &args), &call))
}

/// `argv`: the arguments after `ctl`.
pub fn run(argv: &[String]) -> i32 {
    execute(argv).unwrap_or_else(|e| {
        eprintln!("rustudio ctl: {e}");
        2
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(tool: &str, words: &[&str]) -> Usage<J> {
        arguments(&find(tool).unwrap(), &words.iter().map(|w| w.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn values_take_the_type_the_schema_asks_for() {
        assert_eq!(args("get_tree", &["path=Workspace", "depth=2"]).unwrap(), json!({ "path": "Workspace", "depth": 2 }));
        // Text stays text, whatever it looks like, and keeps its own "=".
        assert_eq!(args("run_luau", &["code=return 1 == 1", "target=server"]).unwrap(), json!({ "code": "return 1 == 1", "target": "server" }));
        assert_eq!(args("get_tree", &["name=12"]).unwrap(), json!({ "name": "12" }));
        assert_eq!(args("read_output", &[r#"levels=["error"]"#]).unwrap(), json!({ "levels": ["error"] }));
        assert_eq!(args("get_tree", &[r#"{"depth": 3}"#, "class=Part"]).unwrap(), json!({ "depth": 3, "class": "Part" }));
    }

    #[test]
    fn a_wrong_argument_is_refused_before_it_is_sent() {
        let e = args("get_tree", &["dept=2"]).unwrap_err();
        assert!(e.contains("no argument \"dept\"") && e.contains("depth"), "{e}");
        assert!(args("get_tree", &[r#"{"dept": 2}"#]).is_err());
        assert!(args("get_tree", &["depth=two"]).is_err());
        assert!(args("get_tree", &["depth=1.5"]).is_err());
        assert!(args("run_luau", &["code=x", "target=studio"]).unwrap_err().contains("edit, server, client"));
        assert!(args("run_luau", &["target=server"]).unwrap_err().contains("needs code="));
        assert!(args("session_info", &["a=1"]).unwrap_err().contains("takes no arguments"));
        assert!(args("get_tree", &["Workspace"]).unwrap_err().contains("isn't key=value"));
    }

    #[test]
    fn options_stand_anywhere() {
        let words = |a: &[&str]| parse(&a.iter().map(|w| w.to_string()).collect::<Vec<_>>());
        let want = Call { pid: Some(7), json: false, out: Some("a.png".into()), words: vec!["screenshot".into()] };
        assert_eq!(words(&["screenshot", "--out", "a.png", "--pid", "7"]).unwrap(), want);
        assert!(words(&["--pid", "x"]).is_err() && words(&["--nope"]).is_err() && words(&["--out"]).is_err());
    }

    #[test]
    fn several_pictures_get_a_file_each() {
        let dir = std::env::temp_dir().join(format!("rustudio-ctl-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let out = dir.join("view.png");
        let call = Call { out: Some(out.clone()), ..Default::default() };
        let result = json!({ "content": [{ "type": "text", "text": "two" }, { "type": "image", "data": "YQ==" }, { "type": "image", "data": "Yg==" }] });
        assert_eq!(show(&result, &call), 0);
        assert_eq!(std::fs::read(&out).unwrap(), b"a");
        assert_eq!(std::fs::read(dir.join("view-1.png")).unwrap(), b"b");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn every_tool_has_a_line_and_a_page() {
        assert_eq!(list(None).lines().count(), tools::list().len());
        assert!(list(Some(&"screenshot".into())).lines().any(|l| l.starts_with("screenshot ")));
        for t in tools::list() {
            let page = describe(&t);
            for key in t["inputSchema"]["properties"].as_object().unwrap().keys() {
                assert!(page.contains(&format!("\n  {key} (")), "{page}");
            }
        }
    }
}
