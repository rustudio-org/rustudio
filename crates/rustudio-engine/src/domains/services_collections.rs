//! CollectionService's collections: what each `CreateCollection` handle
//! holds, and the events that change it (services.luau has the handle
//! itself).
//!
//! A change is offered only to the collections it can matter to: those that
//! hold the instance, and those whose selector starts from a tag, a name or
//! a class it has (`Keys`). Once a frame, and when an instance is destroyed,
//! the document's journal says which instances to look at again. Only some
//! selectors have their collection worked out anew then: `:has()` when the
//! document changed, and each frame `:in-radius()` and a property whose every
//! change isn't in the journal (`doc::is_collection_prop`).
//!
//! The order things are told in is Roblox's, as the results quoted here
//! have it; `selftest/collections.rs` compares it with a plain version that
//! works every collection out again each time.

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use mlua::{Function, Lua, Table, Value};
use rbx_dom_weak::types::{Ref, Tags, Variant};
use rbx_dom_weak::{ref_order, Instance, TreeOrder, Ustr};
use rustc_hash::{FxHashMap, FxHashSet};
use rustudio_core::doc::{self, Document, Mark, Marks, Reader};
use rustudio_core::{mech, ukey};

use super::query::{Anchor, Query, ABOVE_ATTRS, ABOVE_NAME, ABOVE_PROPS, ABOVE_TAGS};
use crate::runtime::*;

/// A queued collection event (`World::events` under "\0col").
#[derive(Clone)]
pub enum CollectionEvent {
    Changed(Changed),
    /// A new collection's first OnAdded calls.
    First(usize),
    /// A destroyed handle's OnRemoved calls.
    Gone(Function, Vec<Ref>),
    #[cfg(test)]
    Plain(Vec<Value>),
}

#[derive(Clone)]
pub struct Changed {
    pub kind: Kind,
    pub inst: Ref,
    /// The property written ("Parent" for a move).
    pub prop: Option<Ustr>,
    /// The instance's parent at the change: what counts is where it was
    /// made, not where the instance is when the callbacks run.
    pub parent: Ref,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Move,
    Tag,
    Prop,
    Attr,
    Destroy,
}

impl CollectionEvent {
    /// The instances its callbacks can get yet.
    pub fn instances(&self) -> &[Ref] {
        match self {
            Self::Changed(c) => std::slice::from_ref(&c.inst),
            Self::Gone(_, list) => list,
            _ => &[],
        }
    }
}

const ON_ADDED: usize = 0;
const ON_REMOVED: usize = 1;
const ON_CHANGED: usize = 2;

struct Entry {
    root: Ref,
    query: Rc<Query>,
    /// Each member with its place in the order they came.
    members: FxHashMap<Ref, u64>,
    next_place: u64,
    /// Its first OnAdded calls are queued: until they are made no change is
    /// told, or an addition would come ahead of them, or twice.
    initializing: bool,
    /// `members` is right but for `dirty` and what is in `dirty_trees`.
    tracked: bool,
    dirty: FxHashSet<Ref>,
    dirty_trees: FxHashSet<Ref>,
    /// The document's revision `members` was worked out at.
    revision: Option<u64>,
    on: [Option<Function>; 3],
    handle: Value,
}

impl Entry {
    /// Has it worked out anew the next time it is brought up to date.
    fn untrack(&mut self) {
        self.tracked = false;
        self.revision = None;
        self.dirty = FxHashSet::default();
        self.dirty_trees = FxHashSet::default();
    }

    /// `list` in the order its members came.
    fn sort(&self, list: &mut [Ref]) {
        list.sort_by_cached_key(|r| self.members.get(r).copied());
    }

    fn in_order(&self) -> Vec<Ref> {
        let mut list: Vec<Ref> = self.members.keys().copied().collect();
        self.sort(&mut list);
        list
    }
}

/// Live collections by what an instance must have to match.
#[derive(Default)]
struct Keys {
    tags: FxHashMap<String, Vec<usize>>,
    names: FxHashMap<String, Vec<usize>>,
    classes: FxHashMap<String, Vec<usize>>,
    /// The ones of `classes` each class met so far is or inherits from.
    by_class: FxHashMap<Ustr, Vec<usize>>,
    /// Those any instance might match.
    any: Vec<usize>,
    /// Those an ancestor's name, tags or attributes count for.
    above: Vec<usize>,
    /// `Query::spaced` ones.
    spaced: Vec<usize>,
    /// `Query::props` ones.
    props: Vec<usize>,
}

impl Keys {
    fn add(&mut self, id: usize, q: &Query) {
        self.by_class.clear();
        match q.anchors() {
            None => self.any.push(id),
            Some(all) => {
                for of in all {
                    let rank = |a: &&Anchor<'_>| match a {
                        Anchor::Tag(_) => 0,
                        Anchor::Name(_) => 1,
                        Anchor::Class(_) => 2,
                    };
                    let list = match of.iter().min_by_key(rank).expect("an anchor each") {
                        Anchor::Tag(t) => self.tags.entry(t.to_string()),
                        Anchor::Name(n) => self.names.entry(n.to_string()),
                        Anchor::Class(c) => self.classes.entry(c.to_string()),
                    }
                    .or_default();
                    if list.last() != Some(&id) {
                        list.push(id);
                    }
                }
            }
        }
        if q.above != 0 {
            self.above.push(id);
        }
        if q.spaced {
            self.spaced.push(id);
        }
        if q.props {
            self.props.push(id);
        }
    }

    fn remove(&mut self, id: usize) {
        self.by_class.clear();
        for map in [&mut self.tags, &mut self.names, &mut self.classes] {
            map.retain(|_, list| {
                list.retain(|x| *x != id);
                !list.is_empty()
            });
        }
        for list in [&mut self.any, &mut self.above, &mut self.spaced, &mut self.props] {
            list.retain(|x| *x != id);
        }
    }

    /// The collections `i` could match, some of them twice.
    fn of(&mut self, i: &Instance, mut each: impl FnMut(usize)) {
        self.any.iter().copied().for_each(&mut each);
        if !self.tags.is_empty() {
            let mut tag = |t: &str| {
                if let Some(ids) = self.tags.get(t) {
                    ids.iter().copied().for_each(&mut each);
                }
            };
            match i.properties.get(&ukey!("Tags")) {
                Some(Variant::Tags(t)) => t.iter().for_each(&mut tag),
                Some(Variant::BinaryString(b)) => {
                    if let Ok(t) = Tags::decode(b.as_ref()) {
                        t.iter().for_each(&mut tag);
                    }
                }
                _ => {}
            }
        }
        if !self.names.is_empty() {
            if let Some(ids) = self.names.get(&i.name) {
                ids.iter().copied().for_each(&mut each);
            }
        }
        if !self.classes.is_empty() {
            let classes = &self.classes;
            let ids = self.by_class.entry(i.class).or_insert_with(|| {
                let is = |(c, _): &(&String, &Vec<usize>)| doc::is_a(i.class.as_str(), c);
                classes.iter().filter(is).flat_map(|(_, ids)| ids).copied().collect()
            });
            ids.iter().copied().for_each(&mut each);
        }
    }
}

/// A `Ref` that sorts.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Sorted(Ref);

impl Ord for Sorted {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        ref_order(self.0).cmp(&ref_order(other.0))
    }
}

impl PartialOrd for Sorted {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// The document's instances by class and by name, made when a collection is
/// first looked up by one and kept up from the journal after. It may list
/// some that left the DataModel; the selector is asked about each anyway.
/// (Sets of pairs, not a set for each name: most names are one instance's.)
#[derive(Default)]
struct Index {
    classes: BTreeSet<(usize, Sorted)>,
    /// How many of each class.
    counts: FxHashMap<Ustr, usize>,
    /// (By the name's hash.)
    names: BTreeSet<(u64, Sorted)>,
    of: FxHashMap<Ref, (Ustr, u64)>,
}

fn name_key(name: &str) -> u64 {
    use std::hash::BuildHasher;
    rustc_hash::FxBuildHasher.hash_one(name)
}

fn class_key(class: Ustr) -> usize {
    class.as_str().as_ptr() as usize
}

fn listed<K: Ord + Copy>(set: &BTreeSet<(K, Sorted)>, key: K) -> impl Iterator<Item = Ref> + '_ {
    set.range((key, Sorted(Ref::none()))..).take_while(move |(k, _)| *k == key).map(|(_, r)| r.0)
}

impl Index {
    fn new(d: &Document) -> Self {
        let mut ix = Index::default();
        ix.of.reserve(d.dom.len());
        for i in d.dom.instances() {
            ix.of.insert(i.referent(), (i.class, name_key(&i.name)));
            *ix.counts.entry(i.class).or_default() += 1;
        }
        // (a set made from all at once sorts them once)
        ix.classes = ix.of.iter().map(|(r, (class, _))| (class_key(*class), Sorted(*r))).collect();
        ix.names = ix.of.iter().map(|(r, (_, name))| (*name, Sorted(*r))).collect();
        ix
    }

    fn remove(&mut self, r: Ref) {
        let Some((class, name)) = self.of.remove(&r) else { return };
        self.classes.remove(&(class_key(class), Sorted(r)));
        self.names.remove(&(name, Sorted(r)));
        if let Some(n) = self.counts.get_mut(&class) {
            *n -= 1;
        }
    }

    fn set(&mut self, i: &Instance) {
        let (r, name) = (i.referent(), name_key(&i.name));
        match self.of.insert(r, (i.class, name)) {
            Some((_, old)) if old == name => return,
            Some((_, old)) => {
                self.names.remove(&(old, Sorted(r)));
            }
            None => {
                self.classes.insert((class_key(i.class), Sorted(r)));
                *self.counts.entry(i.class).or_default() += 1;
            }
        }
        self.names.insert((name, Sorted(r)));
    }
}

/// A VM's collections (`Lua` app data).
#[derive(Default)]
pub(super) struct Collections {
    doc_id: u64,
    /// An Actor VM's place in the document's journal (World::vm_marks).
    cursor: Option<u64>,
    index: Option<Index>,
    /// By id, so in the order they were made.
    live: BTreeMap<usize, Entry>,
    last_id: usize,
    /// The collections that hold an instance.
    of: FxHashMap<Ref, Vec<usize>>,
    keys: Keys,
    /// The document's revision every collection was last brought up to, and
    /// whether none can change without it.
    settled: Option<(u64, bool)>,
}

impl Collections {
    fn add_member(&mut self, id: usize, r: Ref) {
        let Some(e) = self.live.get_mut(&id) else { return };
        e.members.insert(r, e.next_place);
        e.next_place += 1;
        self.of.entry(r).or_default().push(id);
    }

    fn remove_member(&mut self, id: usize, r: Ref) {
        if let Some(e) = self.live.get_mut(&id) {
            e.members.remove(&r);
        }
        self.forget(id, r);
    }

    fn forget(&mut self, id: usize, r: Ref) {
        if let Some(ids) = self.of.get_mut(&r) {
            ids.retain(|x| *x != id);
            if ids.is_empty() {
                self.of.remove(&r);
            }
        }
    }

    fn remove(&mut self, id: usize) -> Option<Entry> {
        let e = self.live.remove(&id)?;
        self.keys.remove(id);
        for r in e.members.keys() {
            self.forget(id, *r);
        }
        Some(e)
    }

    /// The collections a change to `i` can matter to, some of them twice.
    fn matter(&mut self, i: &Instance, mut each: impl FnMut(usize)) {
        self.keys.of(i, &mut each);
        if let Some(ids) = self.of.get(&i.referent()) {
            ids.iter().copied().for_each(each);
        }
    }

    /// Takes in what changed since: the index, and for each collection what
    /// it has to look at again.
    /// (A document has one `Reader::Collections`, so one VM besides its Actors'
    /// may read it: all plugins and the Command Bar share the edit document's,
    /// CoreScripts and plugins that of their side of Play. A VM that takes
    /// another's place starts over, by `doc_id`.)
    fn sync(&mut self, w: &mut World) {
        let (mut trees, mut props) = (Vec::new(), Vec::new());
        let mut visit = |m: &Mark| match *m {
            Mark::Tree(r) => trees.push(r),
            Mark::Prop(r, n) => match n.as_str() {
                "Name" => props.push((r, ABOVE_NAME)),
                "Tags" => props.push((r, ABOVE_TAGS)),
                "Attributes" => props.push((r, ABOVE_ATTRS)),
                n if doc::is_collection_prop(n) => props.push((r, ABOVE_PROPS)),
                _ => {}
            },
        };
        let known = if w.actor_owner.is_some() {
            match w.vm_marks(Reader::Collections, &mut self.cursor) {
                Marks::Some(m) => {
                    m.iter().for_each(visit);
                    true
                }
                Marks::All => false,
            }
        } else {
            w.dm().watch_collection_props(!self.keys.props.is_empty());
            w.dm().visit_marks_for(Reader::Collections, &mut visit)
        };
        let d = w.d();
        if !known || self.doc_id != d.id {
            self.doc_id = d.id;
            self.index = None;
            self.settled = None;
            self.live.values_mut().for_each(Entry::untrack);
            return;
        }
        let root = d.dom.root_ref();
        // (what isn't brought up to date for long, or fails each time, must not
        // gather changes without end)
        let most = (d.dom.len() / mech::QUERY_WALK_SHARE).max(mech::COLLECTION_DIRTY_MIN);
        let mut dirty: Vec<(usize, Ref)> = Vec::new();
        for r in trees {
            if !d.exists(r) {
                // (freed: each instance of a tree that is gets its mark)
                if let Some(ix) = &mut self.index {
                    ix.remove(r);
                }
                dirty.extend(self.of.get(&r).into_iter().flatten().map(|id| (*id, r)));
                continue;
            }
            let inside = r == root || d.is_ancestor(root, r);
            for i in d.dom.descendants_of(r) {
                match &mut self.index {
                    Some(ix) if inside => ix.set(i),
                    Some(ix) => ix.remove(i.referent()),
                    None => {}
                }
                if !self.live.is_empty() {
                    self.matter(i, |id| dirty.push((id, i.referent())));
                }
            }
        }
        for (r, what) in props {
            let Some(i) = d.dom.get_by_ref(r) else { continue };
            if let Some(ix) = self.index.as_mut().filter(|ix| what == ABOVE_NAME && ix.of.contains_key(&r)) {
                ix.set(i);
            }
            if self.live.is_empty() {
                continue;
            }
            self.matter(i, |id| dirty.push((id, r)));
            for id in &self.keys.above {
                if let Some(e) = self.live.get_mut(id).filter(|e| e.tracked && e.query.above & what != 0) {
                    e.dirty_trees.insert(r);
                    if e.dirty_trees.len() > most {
                        e.untrack();
                    }
                }
            }
        }
        for (id, r) in dirty {
            if let Some(e) = self.live.get_mut(&id).filter(|e| e.tracked) {
                e.dirty.insert(r);
                if e.dirty.len() > most {
                    e.untrack();
                }
            }
        }
    }
}

fn collections(lua: &Lua) -> mlua::Result<mlua::AppDataRefMut<'_, Collections>> {
    lua.app_data_mut::<Collections>().ok_or_else(|| rt_err("services domain not installed"))
}

fn in_data_model(d: &Document, r: Ref) -> bool {
    let root = d.dom.root_ref();
    r == root || d.is_ancestor(root, r)
}

fn is_destroyed(w: &World, r: Ref) -> bool {
    w.destroyed.contains(&r) || !w.d().exists(r)
}

/// What matches `query` below `root` now (`Query::find`).
fn find(lua: &Lua, root: Ref, query: &Query) -> mlua::Result<Vec<Ref>> {
    let indexed = if query.is_by_tag() { None } else { look_up(lua, root, query)? };
    query.find(lua, root, indexed)
}

/// Every instance below `root` that could match, in tree order, looked up by
/// what they must have; None when that would be no less than walking.
fn look_up(lua: &Lua, root: Ref, query: &Query) -> mlua::Result<Option<Vec<Ref>>> {
    let Some(anchors) = query.anchors().filter(|a| !a.is_empty()) else { return Ok(None) };
    let most = {
        let mut w = world(lua)?;
        let mut c = collections(lua)?;
        c.sync(&mut w);
        let d = w.d();
        // (outside the DataModel the journal doesn't tell of moves)
        if !in_data_model(d, root) {
            return Ok(None);
        }
        if c.index.is_none() {
            c.index = Some(Index::new(d));
        }
        d.dom.len() / mech::QUERY_WALK_SHARE
    };
    let mut found: Vec<Ref> = Vec::new();
    for of in &anchors {
        let named = of.iter().find_map(|a| if let Anchor::Name(n) = a { Some(name_key(n)) } else { None });
        let class = of.iter().find_map(|a| if let Anchor::Class(c) = a { Some(*c) } else { None });
        if let (None, None, Some(Anchor::Tag(tag))) = (named, class, of.first()) {
            // (reading a tag's list settles the order of what was tagged
            // since the last read, which is a tag collection's order)
            if world(lua)?.d().has_marks_for(Reader::Tags) {
                return Ok(None);
            }
            found.extend(ext::tagged(lua, tag)?);
        } else {
            let c = collections(lua)?;
            let Some(ix) = &c.index else { return Ok(None) };
            let classes: Vec<(&Ustr, &usize)> = class
                .map(|class| ix.counts.iter().filter(|(c, _)| doc::is_a(c.as_str(), class)).collect())
                .unwrap_or_default();
            let of_class: usize = classes.iter().map(|(_, n)| **n).sum();
            let fewest = if class.is_some() { of_class.min(most + 1) } else { most + 1 };
            match named {
                Some(key) if listed(&ix.names, key).take(fewest).count() < fewest => found.extend(listed(&ix.names, key)),
                _ if class.is_some() && of_class <= most => {
                    found.extend(classes.iter().flat_map(|(c, _)| listed(&ix.classes, class_key(**c))));
                }
                _ => return Ok(None),
            }
        }
        if found.len() > most {
            return Ok(None);
        }
    }
    if anchors.len() > 1 {
        let mut seen = FxHashSet::default();
        found.retain(|r| seen.insert(*r));
    }
    found.retain(|r| *r != root);
    Ok(Some(world(lua)?.d().dom.in_tree_order(root, TreeOrder::DepthFirst, &[], found)))
}

fn queue(lua: &Lua, event: CollectionEvent) -> mlua::Result<()> {
    let mut w = world(lua)?;
    let (seq, depth) = (w.conn_seq, w.defer_depth);
    w.events.push((Ref::none(), ukey!("\0col"), event.into(), seq, depth));
    Ok(())
}

/// Runs a callback on `r`, as task.spawn does.
fn call(lua: &Lua, callback: &Function, r: Ref, prop: Option<Ustr>) -> mlua::Result<()> {
    let prop = prop.map(|p| lua.create_string(p.as_str())).transpose()?;
    super::impl_fn(lua, "collection_call")?.call((callback, inst_value(lua, r)?, prop))
}

/// CreateCollection, its arguments checked: a new collection's id.
fn create(lua: &Lua, query: Query, root: Ref, handle: Value) -> mlua::Result<usize> {
    {
        let mut w = world(lua)?;
        collections(lua)?.sync(&mut w);
    }
    let mut found = find(lua, root, &query)?;
    list_access(lua, &found)?;
    let mut w = world(lua)?;
    if query.props && w.actor_owner.is_none() {
        w.dm().watch_collection_props(true);
    }
    let d = w.d();
    // Its members in tree order, as its first OnAdded calls come (as
    // recorded in Studio: "after assigning OnAdded(A) OnAdded(B)"); a tag's
    // own list keeps no such order.
    if query.is_by_tag() {
        found = d.dom.in_tree_order(root, TreeOrder::DepthFirst, &[], found);
    }
    let mut c = collections(lua)?;
    c.last_id += 1;
    let id = c.last_id;
    c.keys.add(id, &query);
    let entry = Entry {
        root,
        members: FxHashMap::with_capacity_and_hasher(found.len(), Default::default()),
        next_place: 0,
        initializing: true,
        tracked: query.is_journaled() && in_data_model(d, root),
        query: Rc::new(query),
        dirty: FxHashSet::default(),
        dirty_trees: FxHashSet::default(),
        revision: Some(d.revision),
        on: [None, None, None],
        handle,
    };
    c.live.insert(id, entry);
    for r in found {
        c.add_member(id, r);
    }
    c.settled = None;
    drop((c, w));
    super::state(lua)?.has_collections = true;
    queue(lua, CollectionEvent::First(id))?;
    Ok(id)
}

/// What `refresh` has to do.
enum Work {
    Nothing,
    /// These came (in what order is yet to be found) and went.
    Known(Vec<Ref>, Vec<Ref>),
    All,
}

fn work(lua: &Lua, id: usize, destroyed: bool) -> mlua::Result<(Work, Ref, Rc<Query>)> {
    let mut w = world(lua)?;
    let mut c = collections(lua)?;
    c.sync(&mut w);
    let d = w.d();
    let Some(e) = c.live.get_mut(&id) else { return Err(rt_err("Collection does not exist")) };
    let (root, query) = (e.root, e.query.clone());
    if e.initializing {
        return Ok((Work::Nothing, root, query));
    }
    if is_destroyed(&w, root) {
        c.remove(id);
        return Ok((Work::Nothing, root, query));
    }
    if !e.tracked || !query.is_journaled() || !in_data_model(d, root) {
        // (nothing but scripts ran since, when it is for a destroyed instance)
        let same = e.revision == Some(d.revision) && (destroyed || !query.is_live());
        return Ok((if same { Work::Nothing } else { Work::All }, root, query));
    }
    for top in std::mem::take(&mut e.dirty_trees) {
        if d.exists(top) {
            e.dirty.extend(d.dom.descendants_of(top).map(|i| i.referent()));
        }
    }
    let (mut added, mut removed) = (Vec::new(), Vec::new());
    for r in &e.dirty {
        // (an error leaves them all for the next frame, which fails again)
        let Some(matches) = query.answer(query.finds(d, root, *r))? else { return Ok((Work::All, root, query)) };
        match (matches, e.members.contains_key(r)) {
            (true, false) => added.push(*r),
            (false, true) => removed.push(*r),
            _ => {}
        }
    }
    e.dirty.clear();
    e.sort(&mut removed);
    Ok((Work::Known(added, removed), root, query))
}

/// Brings a collection up to date, and tells it what went and came.
/// `destroyed`: for a destroyed instance, not for a new frame.
fn refresh(lua: &Lua, id: usize, destroyed: bool) -> mlua::Result<()> {
    let by_tag = {
        let w = world(lua)?;
        let is = |e: &&Entry| {
            e.query.is_by_tag() && !e.initializing && !is_destroyed(&w, e.root) && in_data_model(w.d(), e.root)
        };
        collections(lua)?.live.get(&id).filter(is).map(|e| e.query.clone())
    };
    // (where an instance that is tagged, or tagged again, goes in its tag's
    // list depends on when the list was last read: it is read as often as if
    // the collection was worked out again)
    if let Some(query) = by_tag {
        query.read_tags(lua)?;
    }
    let (work, root, query) = work(lua, id, destroyed)?;
    let (added, removed) = match work {
        Work::Nothing => return Ok(()),
        Work::Known(added, removed) if added.len() > 1 => {
            let added = if query.is_by_tag() {
                let new: FxHashSet<Ref> = added.into_iter().collect();
                let mut all = find(lua, root, &query)?;
                all.retain(|r| new.contains(r));
                all
            } else {
                world(lua)?.d().dom.in_tree_order(root, TreeOrder::DepthFirst, &[], added)
            };
            (added, removed)
        }
        Work::Known(added, removed) => (added, removed),
        Work::All => {
            let now = find(lua, root, &query)?;
            let w = world(lua)?;
            let d = w.d();
            let mut c = collections(lua)?;
            let Some(e) = c.live.get_mut(&id) else { return Ok(()) };
            e.tracked = query.is_journaled() && in_data_model(d, root);
            e.revision = Some(d.revision);
            (e.dirty, e.dirty_trees) = Default::default();
            let kept: FxHashSet<Ref> = now.iter().copied().collect();
            let mut removed: Vec<Ref> = e.members.keys().copied().filter(|r| !kept.contains(r)).collect();
            e.sort(&mut removed);
            (now.into_iter().filter(|r| !e.members.contains_key(r)).collect(), removed)
        }
    };
    if added.is_empty() && removed.is_empty() {
        return Ok(());
    }
    let on = {
        let mut c = collections(lua)?;
        removed.iter().for_each(|r| c.remove_member(id, *r));
        added.iter().for_each(|r| c.add_member(id, *r));
        c.live.get(&id).map(|e| e.on.clone())
    };
    let Some(on) = on else { return Ok(()) };
    for (which, list) in [(ON_REMOVED, removed), (ON_ADDED, added)] {
        let Some(callback) = callback(lua, id, which).or_else(|| on[which].clone()) else { continue };
        for r in list {
            call(lua, &callback, r, None)?;
        }
    }
    Ok(())
}

fn callback(lua: &Lua, id: usize, which: usize) -> Option<Function> {
    collections(lua).ok()?.live.get(&id)?.on[which].clone()
}

/// The first live collection made after `id`.
fn next(lua: &Lua, id: usize) -> mlua::Result<Option<usize>> {
    Ok(collections(lua)?.live.range(id + 1..).next().map(|(id, _)| *id))
}

/// Brings every collection up to date: once a frame, and when an instance
/// was destroyed (`destroyed`), which also ends those whose root is gone
/// before their first OnAdded calls.
pub(super) fn refresh_all(lua: &Lua, destroyed: bool) -> mlua::Result<()> {
    let revision = {
        let mut w = world(lua)?;
        let mut c = collections(lua)?;
        c.sync(&mut w);
        let revision = w.d().revision;
        if c.settled.is_some_and(|(at, still)| at == revision && (destroyed || still)) {
            return Ok(());
        }
        revision
    };
    let (mut at, mut alive) = (0, false);
    while let Some(id) = next(lua, at)? {
        let ended = destroyed && {
            let w = world(lua)?;
            collections(lua)?.live.get(&id).is_some_and(|e| is_destroyed(&w, e.root))
        };
        if ended {
            collections(lua)?.remove(id);
        } else {
            refresh(lua, id, destroyed)?;
        }
        alive |= collections(lua)?.live.contains_key(&id);
        at = id;
    }
    if !alive {
        super::state(lua)?.has_collections = false;
    }
    let w = world(lua)?;
    let mut c = collections(lua)?;
    let settled = w.d().revision == revision
        && c.live.values().all(|e| !e.initializing && (e.tracked || e.revision == Some(revision)));
    let still = c.live.values().all(|e| !e.query.is_live());
    c.settled = settled.then_some((revision, still));
    Ok(())
}

/// The first of `list` that is a member and no longer matches, or matches
/// and isn't one: its place in `list`, and whether it matches.
fn first_change(lua: &Lua, id: usize, list: &[Ref]) -> mlua::Result<Option<(usize, bool)>> {
    let (query, root, from) = {
        let w = world(lua)?;
        let c = collections(lua)?;
        let Some(e) = c.live.get(&id).filter(|e| !e.initializing && !is_destroyed(&w, e.root)) else { return Ok(None) };
        let mut from = 0;
        while e.query.is_plain() {
            let Some(r) = list.get(from) else { return Ok(None) };
            let Some(matches) = e.query.answer(e.query.matches_in(w.d(), e.root, *r))? else { break };
            if matches != e.members.contains_key(r) {
                return Ok(Some((from, matches)));
            }
            from += 1;
        }
        (e.query.clone(), e.root, from)
    };
    for (at, r) in list.iter().enumerate().skip(from) {
        let matches = query.matches(lua, root, *r)?;
        if collections(lua)?.live.get(&id).is_some_and(|e| matches != e.members.contains_key(r)) {
            return Ok(Some((at, matches)));
        }
    }
    Ok(None)
}

/// Looks at each of `list` as the event finds it, and tells what joined or
/// left. Whether anything was told.
fn look_at(lua: &Lua, id: usize, list: &[Ref]) -> mlua::Result<bool> {
    let (mut from, mut told) = (0, false);
    while let Some((at, matches)) = first_change(lua, id, &list[from..])? {
        let r = list[from + at];
        from += at + 1;
        let which = {
            let mut c = collections(lua)?;
            if matches {
                c.add_member(id, r);
                ON_ADDED
            } else {
                c.remove_member(id, r);
                ON_REMOVED
            }
        };
        if let Some(callback) = callback(lua, id, which) {
            call(lua, &callback, r, None)?;
            told = true;
        }
    }
    Ok(told)
}

/// One collection's part of a change. Whether it was told anything.
fn change_one(lua: &Lua, id: usize, ev: &Changed, later_tag: bool) -> mlua::Result<bool> {
    let (inside, moved, query, root) = {
        let w = world(lua)?;
        let d = w.d();
        let c = collections(lua)?;
        let Some(e) = c.live.get(&id) else { return Ok(false) };
        // Ignore changes made outside this collection. An exit can remove
        // old members, but never counts as an in-scope write.
        let inside = ev.parent.is_some() && (ev.parent == e.root || d.is_ancestor(e.root, ev.parent));
        if !inside && (ev.kind != Kind::Move || d.is_ancestor(e.root, ev.inst)) {
            return Ok(false);
        }
        // (a write's hook, heard ahead of the instance's own Changed, leaves
        // a move made since to that move's hook, as recorded in Studio: "write
        // then out A1.Changed(Name) OnRemoved(A1)")
        let parent = d.dom.get_by_ref(ev.inst).map_or(Ref::none(), |i| i.parent());
        let moved = matches!(ev.kind, Kind::Prop | Kind::Attr) && parent != ev.parent;
        (inside, moved, e.query.clone(), e.root)
    };
    let mut told = false;
    // The event's own instance joins or leaves first, its OnChanged follows,
    // then whatever else changed (as recorded in Studio: "two added
    // OnAdded(E) OnChanged(E,string:Parent) OnAdded(F)
    // OnChanged(F,string:Parent)").
    // (a move with a tag change queued after it leaves the instance to that
    // tag's hook: run_collection_hook)
    if !moved && !later_tag {
        told |= look_at(lua, id, &[ev.inst])?;
    }
    if inside && matches!(ev.kind, Kind::Move | Kind::Prop) {
        let is_member = collections(lua)?.live.get(&id).is_some_and(|e| e.members.contains_key(&ev.inst));
        if let Some(callback) = callback(lua, id, ON_CHANGED).filter(|_| is_member) {
            if query.matches(lua, root, ev.inst)? {
                call(lua, &callback, ev.inst, ev.prop)?;
                told = true;
            }
        }
    }
    // Then the event's subtree, each node as the event finds it: the rest of
    // the collection waits for its own events (as recorded in Studio: "add
    // tag deferred 3", a tag added after a task.defer isn't counted in it).
    // A write or tag reaches descendants only through a combinator.
    if ev.kind == Kind::Move || query.spaced {
        let below: Vec<Ref> = {
            let w = world(lua)?;
            let d = w.d();
            let Some(i) = d.dom.get_by_ref(ev.inst).filter(|i| !i.children().is_empty()) else { return Ok(told) };
            let mut stack: Vec<Ref> = i.children().iter().rev().copied().collect();
            let mut below = Vec::new();
            while let Some(r) = stack.pop() {
                below.push(r);
                stack.extend(d.dom.get_by_ref(r).into_iter().flat_map(|i| i.children().iter().rev()));
            }
            below
        };
        told |= look_at(lua, id, &below)?;
    }
    Ok(told)
}

/// The collections made after `after` that `ev` can matter to.
fn concerned(lua: &Lua, ev: &Changed, after: usize) -> mlua::Result<BTreeSet<usize>> {
    let w = world(lua)?;
    let d = w.d();
    let mut c = collections(lua)?;
    let mut ids = BTreeSet::new();
    let Some(i) = d.dom.get_by_ref(ev.inst) else {
        ids.extend(c.of.get(&ev.inst).into_iter().flatten().copied().filter(|id| *id > after));
        return Ok(ids);
    };
    let mut add = |id: usize| {
        if id > after {
            ids.insert(id);
        }
    };
    c.matter(i, &mut add);
    let all = ev.kind == Kind::Move;
    if (all || !c.keys.spaced.is_empty()) && !i.children().is_empty() {
        let spaced = std::mem::take(&mut c.keys.spaced);
        for i in d.dom.descendants_of(ev.inst).skip(1) {
            c.matter(i, |id| {
                if all || spaced.contains(&id) {
                    add(id);
                }
            });
        }
        c.keys.spaced = spaced;
    }
    Ok(ids)
}

/// A queued move, tag change or write reaches the collections, in the order
/// they were made.
fn change(lua: &Lua, ev: &Changed, later_tag: bool) -> mlua::Result<()> {
    let (mut at, mut alive) = (0, false);
    let mut ids = concerned(lua, ev, at)?;
    while let Some(id) = ids.pop_first() {
        alive |= next(lua, at)?.is_some_and(|n| n < id);
        let told = change_one(lua, id, ev, later_tag)?;
        alive |= collections(lua)?.live.contains_key(&id);
        at = id;
        if told {
            // (its callbacks may have changed anything)
            ids = concerned(lua, ev, at)?;
        }
    }
    alive = alive || next(lua, at)?.is_some();
    if !alive {
        super::state(lua)?.has_collections = false;
    }
    Ok(())
}

/// Runs a queued event. `later_tag`: a tag change of the instance is queued
/// after it.
pub(super) fn run(lua: &Lua, event: &CollectionEvent, later_tag: bool) -> mlua::Result<()> {
    #[cfg(test)]
    if let Ok(hook) = super::impl_fn(lua, "plain_hook") {
        return run_plain(lua, &hook, event, later_tag);
    }
    match event {
        CollectionEvent::Changed(ev) if ev.kind == Kind::Destroy => refresh_all(lua, true),
        CollectionEvent::Changed(ev) => change(lua, ev, later_tag),
        CollectionEvent::First(id) => {
            let (list, query, root, callback) = {
                let mut c = collections(lua)?;
                c.settled = None;
                let Some(e) = c.live.get_mut(id) else { return Ok(()) };
                e.initializing = false;
                let Some(callback) = e.on[ON_ADDED].clone() else { return Ok(()) };
                (e.in_order(), e.query.clone(), e.root, callback)
            };
            for r in list {
                let is_member = collections(lua)?.live.get(id).is_some_and(|e| e.members.contains_key(&r));
                if is_member && query.matches(lua, root, r)? {
                    call(lua, &callback, r, None)?;
                }
            }
            Ok(())
        }
        CollectionEvent::Gone(callback, list) => list.iter().try_for_each(|r| call(lua, callback, *r, None)),
        #[cfg(test)]
        CollectionEvent::Plain(_) => Ok(()),
    }
}

/// `run` for the version the tests compare with (selftest/collections.rs).
#[cfg(test)]
fn run_plain(lua: &Lua, hook: &Function, event: &CollectionEvent, later_tag: bool) -> mlua::Result<()> {
    match event {
        CollectionEvent::Plain(args) => hook.call(args.iter().cloned().collect::<mlua::MultiValue>()),
        CollectionEvent::Changed(ev) => {
            let kind = match ev.kind {
                Kind::Move => "move",
                Kind::Tag => "tag",
                Kind::Prop => "prop",
                Kind::Attr => "attr",
                Kind::Destroy => "destroy",
            };
            let (inst, parent) = (inst_value(lua, ev.inst)?, inst_value(lua, ev.parent)?);
            hook.call((kind, 0, inst, ev.prop.map(|p| p.as_str()), parent, later_tag))
        }
        _ => Ok(()),
    }
}

/// The functions services.luau makes handles with.
pub(super) fn install(lua: &Lua, rs: &Table) -> mlua::Result<()> {
    lua.set_app_data(Collections::default());
    rs.set(
        "collection_create",
        lua.create_function(|lua, (query, root, handle): (mlua::LuaString, Value, Value)| {
            let query = Query::parse(&query.as_bytes()).map_err(rt_err)?;
            create(lua, query, opt_inst(&root).unwrap_or_else(Ref::none), handle)
        })?,
    )?;
    rs.set(
        "collection_alive",
        lua.create_function(|lua, id: usize| Ok(collections(lua)?.live.contains_key(&id)))?,
    )?;
    rs.set(
        "collection_on",
        lua.create_function(|lua, (id, name, callback): (usize, String, Function)| {
            let which = match name.as_str() {
                "OnAdded" => ON_ADDED,
                "OnRemoved" => ON_REMOVED,
                "OnChanged" => ON_CHANGED,
                _ => return Ok(()),
            };
            if let Some(e) = collections(lua)?.live.get_mut(&id) {
                e.on[which] = Some(callback);
            }
            Ok(())
        })?,
    )?;
    rs.set(
        "collection_count",
        lua.create_function(|lua, id: usize| {
            let (list, query, root) = {
                let c = collections(lua)?;
                let Some(e) = c.live.get(&id) else { return Ok(0) };
                (e.in_order(), e.query.clone(), e.root)
            };
            let mut n = 0;
            for r in list {
                n += usize::from(query.matches(lua, root, r)?);
            }
            Ok(n)
        })?,
    )?;
    rs.set(
        "collection_destroy",
        lua.create_function(|lua, id: usize| {
            let gone = collections(lua)?.live.get(&id).map(Entry::in_order).unwrap_or_default();
            let Some(mut e) = collections(lua)?.remove(id) else { return Ok(()) };
            match e.on[ON_REMOVED].take() {
                Some(callback) if !gone.is_empty() => queue(lua, CollectionEvent::Gone(callback, gone)),
                _ => Ok(()),
            }
        })?,
    )?;
    // The handles of the collections an instance is in.
    rs.set(
        "collections_of",
        lua.create_function(|lua, inst: Value| {
            let handles = lua.create_table()?;
            let Some(r) = opt_inst(&inst) else { return Ok(handles) };
            let mut ids = collections(lua)?.of.get(&r).cloned().unwrap_or_default();
            ids.sort_unstable();
            for id in ids {
                let Some((query, root, handle)) =
                    collections(lua)?.live.get(&id).map(|e| (e.query.clone(), e.root, e.handle.clone()))
                else {
                    continue;
                };
                if query.matches(lua, root, r)? {
                    handles.raw_push(handle)?;
                }
            }
            Ok(handles)
        })?,
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::{RunMode, Runtime};
    use rbx_dom_weak::{ustr, InstanceBuilder};

    fn script(d: &mut Document, parent: Ref, source: &str) -> Ref {
        d.dom.insert(parent, InstanceBuilder::new("Script").with_name("T").with_property("Source", source.to_string()))
    }

    fn told(out: &[(rustudio_core::log::Level, String)]) -> Vec<&str> {
        out.iter().filter_map(|(_, t)| t.split("  —").next()?.strip_prefix("TOLD ")).collect()
    }

    /// A selector that fails ends the pass there, for it and the collections
    /// made after it: neither gathers every instance that comes and goes until
    /// it no longer fails, and then both are right.
    #[test]
    fn a_failing_collection_gathers_no_changes_without_end() {
        let mut d = Document::new_place();
        let root = d.dom.root_ref();
        let sss = d.find_child(root, "ServerScriptService").unwrap();
        let s = script(
            &mut d,
            sss,
            r#"
            local CS = game:GetService("CollectionService")
            local bad = Instance.new("Folder", workspace)
            bad.Name = "Bad"
            local h = CS:CreateCollection("[$n>1]", workspace)
            h.OnAdded = function(i) print("TOLD first " .. i.Name) end
            local after = CS:CreateCollection(":not(Part)", workspace)
            task.wait()
            after.OnAdded = function(i) print("TOLD second " .. i.Name) end
            bad:SetAttribute("n", "x")
            while not workspace:FindFirstChild("Stop") do task.wait() end
            bad:SetAttribute("n", 2)
            "#,
        );
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Run));
        rt.bind_globals().unwrap();
        rt.run_script(s);
        let most = |rt: &Runtime| {
            let c = rt.lua.app_data_ref::<Collections>().unwrap();
            c.live.values().map(|e| e.dirty.len() + e.dirty_trees.len()).max().unwrap()
        };
        let mut seen = 0;
        let mut last: Vec<Ref> = Vec::new();
        for _ in 0..30 {
            rt.step(1.0 / 60.0);
            {
                let mut w = rt.world_mut().unwrap();
                let d = w.dm();
                let ws = d.workspace().unwrap();
                for r in std::mem::take(&mut last) {
                    d.mark_tree(r);
                    d.dom.destroy(r);
                }
                for _ in 0..100 {
                    let r = d.dom.insert(ws, InstanceBuilder::new("Part"));
                    d.mark_tree(r);
                    last.push(r);
                }
            }
            seen = seen.max(most(&rt));
        }
        assert!(seen > 500 && seen <= mech::COLLECTION_DIRTY_MIN, "{seen}");
        {
            let mut w = rt.world_mut().unwrap();
            let d = w.dm();
            let ws = d.workspace().unwrap();
            let r = d.dom.insert(ws, InstanceBuilder::new("Folder").with_name("Stop"));
            d.mark_tree(r);
        }
        for _ in 0..4 {
            rt.step(1.0 / 60.0);
        }
        assert_eq!(most(&rt), 0);
        let out = rt.leave().output;
        assert_eq!(told(&out), ["first Bad", "second Stop"], "{out:?}");
    }

    /// The edit document outlives a VM of its plugins: the next one's
    /// collections start from the document as it is, not from the first's
    /// place in the journal.
    #[test]
    fn a_vm_that_takes_over_a_document_starts_over() {
        let source = r##"
            local CS = game:GetService("CollectionService")
            for _, q in { ".T", "#Named", "WedgePart[Anchored=true]", "Seat" } do
                local h = CS:CreateCollection(q, workspace)
                h.OnAdded = function(i) print("TOLD " .. q .. " + " .. i.Name) end
                h.OnRemoved = function(i) print("TOLD " .. q .. " - " .. i.Name) end
            end
        "##;
        let mut d = Document::new_place();
        let (root, ws) = (d.dom.root_ref(), d.workspace().unwrap());
        let sss = d.find_child(root, "ServerScriptService").unwrap();
        d.dom.get_by_ref_mut(ws).unwrap().properties.insert(ustr("SignalBehavior2"), Variant::Enum(rbx_dom_weak::types::Enum::from_u32(2)));
        let s = script(&mut d, sss, source);
        let p = d.dom.insert(ws, InstanceBuilder::new("WedgePart").with_name("P"));
        let mut lent = Some(d);
        for vm in 0..2 {
            let rt = Runtime::new().unwrap();
            rt.enter(World::new(lent.take().unwrap(), RunMode::Run));
            rt.bind_globals().unwrap();
            rt.run_script(s);
            rt.step(1.0 / 60.0);
            let edit = |f: &dyn Fn(&mut Document)| {
                f(rt.world_mut().unwrap().dm());
                rt.step(1.0 / 60.0);
            };
            let set = |key: &'static str, v: Variant| {
                edit(&|d| {
                    d.dom.get_by_ref_mut(p).unwrap().properties.insert(ustr(key), v.clone());
                    d.mark_prop(p, ustr(key));
                })
            };
            let name = |n: &'static str| {
                edit(&|d| {
                    d.dom.get_by_ref_mut(p).unwrap().name = n.to_string();
                    d.mark_prop(p, ustr("Name"));
                })
            };
            set("Tags", Variant::Tags(Tags::from(vec!["T".to_string()])));
            name("Named");
            set("Anchored", Variant::Bool(true));
            let new = std::cell::Cell::new(Ref::none());
            edit(&|d| {
                new.set(d.dom.insert(ws, InstanceBuilder::new("Seat").with_name("New")));
                d.mark_tree(new.get());
            });
            edit(&|d| {
                d.mark_tree(new.get());
                d.dom.transfer_within(new.get(), Ref::none());
            });
            set("Anchored", Variant::Bool(false));
            name("P");
            set("Tags", Variant::Tags(Tags::default()));
            let mut w = rt.leave();
            assert_eq!(
                told(&w.output),
                [
                    ".T + P",
                    "#Named + Named",
                    "WedgePart[Anchored=true] + Named",
                    "Seat + New",
                    "Seat - New",
                    "WedgePart[Anchored=true] - Named",
                    "#Named - P",
                    ".T - P",
                ],
                "VM {vm}: {:?}",
                w.output
            );
            lent = w.doc.take();
        }
    }
}
