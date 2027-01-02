//! Lua values the engine holds for as long as scripts want them: handlers of
//! connections, waiting and delayed threads, the arguments queued for them.
//!
//! An mlua handle takes a slot of one Lua stack, which ends at a million
//! (LUAI_MAXCSTACK) and then stops every call in the VM. Handles are for the
//! values Rust code is working with. How many connections and waiting threads
//! there are is up to scripts (a plugin that watches each instance of a large
//! place has several for each), so those are kept in a Lua table, a slot
//! each, given back when the [`Anchor`] is dropped.

use super::*;
use mlua::{WeakLua, ffi};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// One VM's table of kept values.
pub(super) struct Anchors {
    lua: WeakLua,
    table: Table,
    free: RefCell<Vec<i32>>,
    /// The highest slot given out so far.
    top: Cell<i32>,
}

impl Anchors {
    pub fn new(lua: &Lua) -> mlua::Result<Rc<Self>> {
        Ok(Rc::new(Self { lua: lua.weak(), table: lua.create_table()?, free: RefCell::default(), top: Cell::new(0) }))
    }

    /// Keeps the value on top of `refs`, the VM's ref thread, taking it off.
    unsafe fn keep_top(self: &Rc<Self>, refs: *mut ffi::lua_State) -> Anchor {
        let slot = self.free.borrow_mut().pop().unwrap_or_else(|| {
            self.top.set(self.top.get() + 1);
            self.top.get()
        });
        unsafe { ffi::lua_rawseti(refs, self.table.rs_ref_index(), slot as _) };
        Anchor { store: self.clone(), slot }
    }

    /// Keeps the value at `idx` of `l`.
    ///
    /// # Safety
    /// `l` is a thread of this VM with a value at `idx`.
    pub unsafe fn keep_at(self: &Rc<Self>, l: *mut ffi::lua_State, idx: std::ffi::c_int) -> Anchor {
        unsafe {
            let refs = Lua::rs_ref_thread(l);
            ffi::lua_xpush(l, refs, idx);
            self.keep_top(refs)
        }
    }

    fn keep(self: &Rc<Self>, lua: &Lua, v: impl mlua::IntoLua) -> mlua::Result<Anchor> {
        unsafe {
            lua.exec_raw_lua(|raw| {
                raw.push(v)?;
                let l = raw.state();
                let refs = Lua::rs_ref_thread(l);
                ffi::lua_xmove(l, refs, 1);
                Ok(self.keep_top(refs))
            })
        }
    }

    pub fn function(self: &Rc<Self>, lua: &Lua, f: Function) -> mlua::Result<Anchor> {
        self.keep(lua, f)
    }

    pub fn table(self: &Rc<Self>, lua: &Lua, t: Table) -> mlua::Result<Anchor> {
        self.keep(lua, t)
    }

    pub fn thread(self: &Rc<Self>, lua: &Lua, th: &Thread) -> mlua::Result<ThreadAnchor> {
        Ok(ThreadAnchor { state: th.state(), anchor: self.keep(lua, th)? })
    }

    pub fn value(self: &Rc<Self>, lua: &Lua, v: Value) -> mlua::Result<Held> {
        Ok(match v {
            Value::Nil | Value::Boolean(_) | Value::Integer(_) | Value::Number(_) | Value::Vector(_) | Value::LightUserData(_) => {
                Held::Plain(v)
            }
            v => Held::Anchored(self.keep(lua, v)?),
        })
    }

    pub fn values(self: &Rc<Self>, lua: &Lua, vals: Vec<Value>) -> mlua::Result<Vec<Held>> {
        vals.into_iter().map(|v| self.value(lua, v)).collect()
    }
}

/// A value kept in an [`Anchors`] table until this is dropped.
pub(super) struct Anchor {
    store: Rc<Anchors>,
    slot: i32,
}

impl Anchor {
    pub fn store(&self) -> &Rc<Anchors> {
        &self.store
    }

    /// Pushes the value onto `co`.
    ///
    /// # Safety
    /// `co` is a thread of the value's VM with a free stack slot.
    #[inline]
    pub unsafe fn push(&self, co: *mut ffi::lua_State) {
        unsafe {
            let refs = Lua::rs_ref_thread(co);
            ffi::lua_rawgeti(refs, self.store.table.rs_ref_index(), self.slot as _);
            ffi::lua_xmove(refs, co, 1);
        }
    }

    /// The value, for Rust code to work with.
    pub fn get<T: mlua::FromLua>(&self, lua: &Lua) -> mlua::Result<T> {
        let v = unsafe {
            lua.exec_raw_lua(|raw| {
                let l = raw.state();
                self.push(l);
                let v = raw.rs_stack_value(-1);
                ffi::lua_pop(l, 1);
                v
            })
        };
        T::from_lua(v?, lua)
    }
}

impl Drop for Anchor {
    fn drop(&mut self) {
        // (None while the VM closes: its table goes with it.)
        let Some(lua) = self.store.lua.try_upgrade() else { return };
        // SAFETY: the slot is this anchor's, and the VM is alive.
        unsafe {
            lua.exec_raw_lua(|raw| {
                let refs = Lua::rs_ref_thread(raw.state());
                ffi::lua_pushnil(refs);
                ffi::lua_rawseti(refs, self.store.table.rs_ref_index(), self.slot as _);
            })
        };
        self.store.free.borrow_mut().push(self.slot);
    }
}

/// A kept thread.
pub(super) struct ThreadAnchor {
    state: *mut ffi::lua_State,
    anchor: Anchor,
}

impl ThreadAnchor {
    #[inline]
    pub fn state(&self) -> *mut ffi::lua_State {
        self.state
    }

    pub fn thread(&self, lua: &Lua) -> mlua::Result<Thread> {
        self.anchor.get(lua)
    }
}

/// A queued argument: kept if it is the collector's.
pub(super) enum Held {
    Plain(Value),
    Anchored(Anchor),
}

impl Held {
    pub fn into_value(self, lua: &Lua) -> Value {
        match self {
            Held::Plain(v) => v,
            Held::Anchored(a) => a.get(lua).unwrap_or(Value::Nil),
        }
    }

    pub fn into_values(vals: Vec<Held>, lua: &Lua) -> Vec<Value> {
        vals.into_iter().map(|v| v.into_value(lua)).collect()
    }
}
