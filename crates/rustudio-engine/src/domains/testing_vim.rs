//! VirtualInputManager in test runs: a test's Luau presses keys, clicks,
//! moves the mouse, turns the wheel and types as a player would. Roblox
//! keeps the service to its own scripts (RobloxScriptSecurity); rustudio
//! opens its Send* members only when RUSTUDIO_VIRTUAL_INPUT=1 (the test
//! runner sets it, docs/AGENT-TESTS.md) and refuses them otherwise, as
//! Roblox does.
//!
//! Each call queues an input; the harness takes the queue every frame
//! (`take`) and feeds it to the game as its --key / --click input, so the
//! input goes through the same path as a real player's. Positions are the
//! game view's pixels from its top-left (a GuiObject's AbsolutePosition
//! plus GuiService:GetGuiInset()).

use std::sync::Mutex;

use mlua::{FromLua, Lua, MultiValue, Value};
use rbx_dom_weak::types::Ref;

use super::*;
use crate::ltypes::LEnumItem;

/// An input a test asked for.
#[derive(Clone, Debug, PartialEq)]
pub enum VirtualInput {
    /// SendKeyEvent: a KeyCode's name, down or up.
    Key { key: String, down: bool },
    /// SendMouseButtonEvent: button 0 left, 1 right, 2 middle.
    Button { x: f32, y: f32, button: i64, down: bool },
    /// SendMouseMoveEvent.
    Move { x: f32, y: f32 },
    /// SendMouseWheelEvent: one notch forward or back.
    Wheel { x: f32, y: f32, forward: bool },
    /// SendTextInputCharacterEvent: text typed into the focused TextBox.
    Text(String),
}

static QUEUE: Mutex<Vec<VirtualInput>> = Mutex::new(Vec::new());

/// Whether this run lets scripts send input (RUSTUDIO_VIRTUAL_INPUT=1).
pub fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("RUSTUDIO_VIRTUAL_INPUT").is_ok_and(|v| v == "1"))
}

/// The inputs queued since the last call, oldest first.
pub fn take() -> Vec<VirtualInput> {
    std::mem::take(&mut *QUEUE.lock().unwrap())
}

fn push(input: VirtualInput) {
    QUEUE.lock().unwrap().push(input);
}

fn nth(args: &MultiValue, i: usize) -> Value {
    args.iter().nth(i).cloned().unwrap_or(Value::Nil)
}

fn num(args: &MultiValue, i: usize, name: &str, what: &str) -> mlua::Result<f32> {
    match nth(args, i) {
        Value::Integer(n) => Ok(n as f32),
        Value::Number(n) => Ok(n as f32),
        _ => Err(rt_err(format!("VirtualInputManager:{name}: argument {} ({what}) must be a number", i + 1))),
    }
}

fn boolean(args: &MultiValue, i: usize) -> bool {
    matches!(nth(args, i), Value::Boolean(true))
}

/// The KeyCode argument's name (an Enum.KeyCode item, or its name).
fn key_name(lua: &Lua, v: Value) -> mlua::Result<String> {
    match v {
        Value::String(s) => Ok(s.to_str()?.to_string()),
        Value::UserData(_) => {
            let item = LEnumItem::from_lua(v, lua)?;
            if item.enum_type != "KeyCode" {
                return Err(rt_err("VirtualInputManager:SendKeyEvent: argument 2 must be an Enum.KeyCode"));
            }
            Ok(item.name)
        }
        _ => Err(rt_err("VirtualInputManager:SendKeyEvent: argument 2 must be an Enum.KeyCode")),
    }
}

/// VirtualInputManager's members (args: self, then the call's arguments).
pub fn call(lua: &Lua, name: &str, _this: Ref, args: &MultiValue) -> Option<mlua::Result<MultiValue>> {
    let args: MultiValue = args.iter().skip(1).cloned().collect();
    let args = &args;
    let send = matches!(
        name,
        "SendKeyEvent" | "SendMouseButtonEvent" | "SendMouseMoveEvent" | "SendMouseWheelEvent"
            | "SendTextInputCharacterEvent" | "WaitForInputEventsProcessed"
    );
    if !send {
        return None;
    }
    if !enabled() {
        return Some(Err(rt_err(format!(
            "The current thread cannot call '{name}' (lacking capability RobloxScript)"
        ))));
    }
    let r = (|| -> mlua::Result<MultiValue> {
        match name {
            "SendKeyEvent" => {
                let down = boolean(args, 0);
                let key = key_name(lua, nth(args, 1))?;
                push(VirtualInput::Key { key, down });
            }
            "SendMouseButtonEvent" => {
                let x = num(args, 0, name, "x")?;
                let y = num(args, 1, name, "y")?;
                let button = num(args, 2, name, "mouseButton")? as i64;
                push(VirtualInput::Button { x, y, button, down: boolean(args, 3) });
            }
            "SendMouseMoveEvent" => {
                let x = num(args, 0, name, "x")?;
                let y = num(args, 1, name, "y")?;
                push(VirtualInput::Move { x, y });
            }
            "SendMouseWheelEvent" => {
                let x = num(args, 0, name, "x")?;
                let y = num(args, 1, name, "y")?;
                push(VirtualInput::Wheel { x, y, forward: boolean(args, 2) });
            }
            "SendTextInputCharacterEvent" => {
                let s = match nth(args, 0) {
                    Value::String(s) => s.to_str()?.to_string(),
                    _ => return Err(rt_err(format!("VirtualInputManager:{name}: argument 1 must be a string"))),
                };
                push(VirtualInput::Text(s));
            }
            // (the queue reaches the game at the next frame; a test waits
            // a frame, task.wait(), before it looks at the result)
            _ => {}
        }
        Ok(MultiValue::new())
    })();
    Some(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inputs_queue_in_order_and_are_taken_once() {
        take();
        push(VirtualInput::Key { key: "E".into(), down: true });
        push(VirtualInput::Button { x: 10.0, y: 20.0, button: 0, down: true });
        let got = take();
        assert_eq!(got.len(), 2);
        assert_eq!(got[0], VirtualInput::Key { key: "E".into(), down: true });
        assert!(take().is_empty());
    }
}
