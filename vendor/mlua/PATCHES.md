# mlua 0.12.2, patched for rustudio

Vendored from crates.io (`mlua` 0.12.2, MIT; `LICENSE` is upstream's
licence). Used through `[patch.crates-io]` in the root `Cargo.toml`.
Upstream's examples, tests and benches are left out of the copy.

Changes, marked `rustudio:` in the source (the root `Cargo.toml` describes
the others: reading and writing values on the Lua stack directly, the
compiler's memo and the recent entries of `AppData`):

- `src/state.rs`: `Lua::with_current_state(state, f)` (unsafe, `#[doc(hidden)]`): runs `f`
  with the Lua's current thread set to `state`, then restores it, as mlua
  does around its own callbacks.
- `src/state/raw.rs`, `src/chunk.rs`: a chunk loads as text unless its mode is
  `ChunkMode::Binary`; upstream takes either when no mode is given.
  `Chunk::eval` names the mode: binary for what its own compiler made, text
  otherwise.
- `src/table.rs`: `Table::rs_ref_index()` (`#[doc(hidden)]`) gives the table's
  index on the stack that holds Rust's references.
- `src/types/app_data.rs`: app data can't be added or removed while a scoped
  accessor (`try_with_ref`, `try_with_mut`) has a value borrowed.

Why: rustudio's direct Instance bridge (`src/runtime_routes.rs`) answers
`__index` / `__newindex` / `__namecall` from raw C functions instead of
mlua callbacks. The Rust code it calls must see the Lua thread that made
the call (`current_thread`, `inspect_stack`, and any API call it makes),
which only mlua can set.

Luau doesn't check the operands of bytecode when it runs, so a script's Source
may only ever be text.

That reference stack ends at a million slots. What scripts can make any number
of (handlers, waiting threads) is kept in a Lua table instead
(`crates/rustudio-engine/src/anchors.rs`), which is read and written there by
its index.

The scoped accessors don't count as borrows of the whole container, which would
cost every access. Adding or removing a value under one could move or free what
it refers to, so those two look for borrowed values first.
