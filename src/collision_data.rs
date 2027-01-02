//! CollisionFidelity, CollisionPrecision and FluidFidelity set in the editor:
//! by Properties, a script, a plugin or a tool.
//!
//! Files and Team Create don't have the first two. Roblox reads them back from
//! a part's collision data (PhysicalConfigData) and collides with that, so the
//! data is made again here, in the undo step that set the value. FluidFidelity
//! is stored, but UsePreciseGeometry only works with a mesh for it
//! (AeroMeshData): both are stored here together. The three properties
//! themselves only stay on the part until then.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::sync::Arc;

use rbx_dom_weak::types::{Enum, Ref, SharedString, Variant};
use rbx_dom_weak::{Instance, Ustr};
use rustc_hash::FxHashSet;
use rustudio_core::assets::{AssetStore, Fetch};
use rustudio_core::collision_data::{airflow_mesh, stored_fidelity};
use rustudio_core::doc::{self, Document, Mark, Marks, Reader};
use rustudio_core::{mesh, ukey};
use rustudio_physics::collision::Tuning;
use rustudio_physics::physics_mesh::{stored_config, FIDELITY_BOX, FIDELITY_TUNABLE};

/// Enum.FluidFidelity.UsePreciseGeometry.
pub(crate) const PRECISE_AIRFLOW: u32 = 2;

/// The parts with a value set whose data isn't made yet.
#[derive(Default)]
pub(crate) struct CollisionEdits {
    doc_id: u64,
    parts: Queue,
    /// What a worker is making: splitting a big mesh takes seconds.
    making: Option<Making>,
    made_in_frame: bool,
    /// None: the mesh can't be read.
    made: HashMap<Shape, Option<Data>>,
}

/// Parts in the order they came, each once.
#[derive(Default, Debug)]
struct Queue {
    parts: Vec<Ref>,
    queued: FxHashSet<Ref>,
}

impl Queue {
    fn push(&mut self, r: Ref) {
        if self.queued.insert(r) {
            self.parts.push(r);
        }
    }
}

impl std::ops::Deref for Queue {
    type Target = [Ref];

    fn deref(&self) -> &[Ref] {
        &self.parts
    }
}

struct Making {
    shape: Shape,
    result: Receiver<Option<Data>>,
    /// Whether a part still has the value: not after undo or a newer one.
    wanted: bool,
    stop: Arc<AtomicBool>,
}

impl Drop for Making {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// What a part stores for a value.
type Data = Vec<(Ustr, Variant)>;

/// Parts alike in these share their data.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Shape {
    mesh: String,
    /// InitialSize, where the part has one.
    size: Option<[u32; 3]>,
    value: Value,
}

/// A value that needs data made from the part's mesh.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Value {
    Collision { fidelity: u32, union: bool, tuning: Option<TunedFor> },
    PreciseAirflow { union: bool },
}

/// What Tunable's pieces depend on besides the mesh: the part's Size, and its
/// precision where it has one.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct TunedFor {
    size: [u32; 3],
    precision: Option<u32>,
}

impl Value {
    /// What the user set.
    fn property(self) -> &'static str {
        match self {
            Self::Collision { .. } => "CollisionFidelity",
            Self::PreciseAirflow { .. } => "FluidFidelity",
        }
    }
}

impl Shape {
    fn data(&self, mesh: &[u8], stop: &AtomicBool) -> Option<Data> {
        let mesh = mesh::parse(mesh).ok()?;
        let extent = mesh::initial_size(&mesh)?;
        let size = self.size.map_or(extent, |s| glam::Vec3::from_array(s.map(f32::from_bits)));
        Some(match self.value {
            Value::Collision { fidelity, union, tuning } => {
                let tuning = Tuning {
                    union,
                    size: tuning.map(|t| glam::Vec3::from_array(t.size.map(f32::from_bits))),
                    precision: tuning.and_then(|t| t.precision).map(f32::from_bits),
                    stop: &|| stop.load(Ordering::Relaxed),
                };
                stored_config(&mesh, size, fidelity, tuning).dom_properties().into()
            }
            Value::PreciseAirflow { union } => airflow(PRECISE_AIRFLOW, airflow_mesh(&mesh, size, union)),
        })
    }
}

/// What a part stores for a FluidFidelity.
fn airflow(value: u32, mesh: Vec<u8>) -> Data {
    vec![
        (ukey!("FluidFidelityInternal"), Variant::Enum(Enum::from_u32(value))),
        (ukey!("AeroMeshData"), Variant::SharedString(SharedString::new(mesh))),
    ]
}

/// The FluidFidelity `inst` stores, and whether with a mesh.
fn stored_airflow(inst: &Instance) -> (u32, bool) {
    let value = match inst.properties.get(&ukey!("FluidFidelityInternal")) {
        Some(Variant::Enum(e)) => e.to_u32(),
        _ => 0,
    };
    let mesh = matches!(inst.properties.get(&ukey!("AeroMeshData")), Some(Variant::SharedString(s)) if !s.data().is_empty());
    (value, mesh)
}

fn value_keys() -> [Ustr; 2] {
    [ukey!("CollisionFidelity"), ukey!("CollisionPrecision")]
}

fn is_set(inst: &Instance) -> bool {
    let [fidelity, precision] = value_keys();
    doc::is_a(&inst.class, "TriangleMeshPart")
        && [fidelity, precision, ukey!("FluidFidelity")].iter().any(|key| inst.properties.contains_key(key))
}

/// The CollisionFidelity and CollisionPrecision `inst` is to have: those set on
/// it, else its data's. Precision is as the data keeps it, in steps of 1/255;
/// a part that only now becomes Tunable has none until its mesh is split.
pub(crate) fn wanted(doc: &Document, inst: &Instance) -> (u32, Option<f32>) {
    let (stored, stored_precision) = stored_fidelity(doc, inst);
    let [fidelity, precision] = value_keys().map(|key| inst.properties.get(&key));
    let fidelity = if let Some(Variant::Enum(e)) = fidelity { e.to_u32() } else { stored };
    let precision = match precision {
        Some(Variant::Float32(p)) => Some(p.max(0.0).min(1.0)),
        _ => (stored == FIDELITY_TUNABLE).then_some(stored_precision),
    };
    (fidelity, precision.map(|p| (p * 255.0).round() / 255.0))
}

/// The properties that set what `wanted` says.
pub(crate) fn values(fidelity: u32, precision: Option<f32>) -> impl Iterator<Item = (Ustr, Variant)> {
    let [fidelity_key, precision_key] = value_keys();
    let precision = precision.filter(|_| fidelity == FIDELITY_TUNABLE).map(|p| (precision_key, Variant::Float32(p)));
    std::iter::once((fidelity_key, Variant::Enum(Enum::from_u32(fidelity)))).chain(precision)
}

fn mesh_uri(doc: &Document, r: Ref) -> Option<String> {
    if doc.class_of(r)? == "MeshPart" {
        crate::properties::mesh_uri(doc, r)
    } else {
        mesh::union_mesh(doc, r).map(|asset| asset.id)
    }
}

/// The data of a `Shape`, when it is asked for.
enum Lookup {
    Made(Data),
    /// The mesh can't be read.
    Failed,
    Making,
    Downloading,
}

impl CollisionEdits {
    /// `all`: made now, unless its mesh has to be downloaded.
    fn data(&mut self, shape: Shape, all: bool, folder: Option<&std::path::Path>, assets: &mut AssetStore) -> Lookup {
        if let Some(made) = self.made.get(&shape) {
            return made.clone().map_or(Lookup::Failed, Lookup::Made);
        }
        if let Some(making) = self.making.as_mut() {
            if making.shape == shape {
                making.wanted = true;
                if !all {
                    return Lookup::Making;
                }
                let made = making.result.recv().ok().flatten();
                self.making = None;
                self.made.insert(shape, made.clone());
                return made.map_or(Lookup::Failed, Lookup::Made);
            }
            if !all {
                return Lookup::Making;
            }
        }
        // (The browser makes them in the frame: one each.)
        if cfg!(target_arch = "wasm32") && !all && std::mem::replace(&mut self.made_in_frame, true) {
            return Lookup::Making;
        }
        let mesh = match rustudio_core::assets::cached_bytes(&shape.mesh, folder) {
            Some(bytes) => Fetch::Ready(bytes.into()),
            None => match rustudio_core::assets::cloud_asset_ref(&shape.mesh) {
                Some(asset) => assets.fetch(asset),
                None => Fetch::Unavailable("no mesh".into()),
            },
        };
        let made = match mesh {
            Fetch::Pending => return Lookup::Downloading,
            Fetch::Unavailable(_) => None,
            Fetch::Ready(mesh) if all || cfg!(target_arch = "wasm32") => shape.data(&mesh, &AtomicBool::new(false)),
            Fetch::Ready(mesh) => {
                let (send, result) = channel();
                let stop = Arc::new(AtomicBool::new(false));
                self.making = Some(Making { shape: shape.clone(), result, wanted: true, stop: stop.clone() });
                let work = move || drop(send.send(shape.data(&mesh, &stop)));
                if let Err(e) = std::thread::Builder::new().name("collision-data".into()).spawn(work) {
                    log::warn!("collision data: {e}");
                }
                return Lookup::Making;
            }
        };
        self.made.insert(shape, made.clone());
        made.map_or(Lookup::Failed, Lookup::Made)
    }
}

impl crate::app::Editor {
    pub(crate) fn has_collision_edits(&self) -> bool {
        !self.collision_edits.parts.is_empty()
    }

    /// Makes the data of the parts whose value was set. Each frame applies what
    /// is ready; a save waits for `all` that is on this machine.
    pub(crate) fn settle_collision_data(&mut self, all: bool) {
        if self.game.play.is_some() {
            return;
        }
        let doc = &mut self.game.doc;
        let edits = &mut self.collision_edits;
        if edits.doc_id != doc.id {
            *edits = CollisionEdits { doc_id: doc.id, ..Default::default() };
        }
        // (All: a place just opened. Nothing was set in it yet.)
        if let Marks::Some(marks) = doc.marks_for(Reader::CollisionData) {
            for mark in marks {
                match mark {
                    Mark::Prop(r, _) => edits.parts.push(r),
                    Mark::Tree(r) => {
                        for child in doc.subtree(r) {
                            if doc.dom.get_by_ref(child).is_some_and(is_set) {
                                edits.parts.push(child);
                            }
                        }
                    }
                }
            }
        }
        edits.made_in_frame = false;
        if let Some(making) = &mut edits.making {
            making.wanted = false;
            let made = making.result.try_recv();
            if made != Err(TryRecvError::Empty) {
                edits.made.insert(making.shape.clone(), made.ok().flatten());
                edits.making = None;
            }
        }
        let folder = doc.path.as_deref().and_then(|p| p.parent()).map(|p| p.to_path_buf());
        let mut warnings = Vec::new();
        for r in std::mem::take(&mut edits.parts).parts {
            let Some(inst) = doc.dom.get_by_ref(r).filter(|i| is_set(i)) else { continue };
            // (What gave a part its value, the value, and whether the part
            // reads as that already.)
            let mut values = Vec::new();
            if let Some(cause) = value_keys().into_iter().find(|key| inst.properties.contains_key(key)) {
                let (fidelity, precision) = wanted(doc, inst);
                let stored = stored_fidelity(doc, inst);
                let same = stored.0 == fidelity && (fidelity != FIDELITY_TUNABLE || Some(stored.1) == precision);
                let tuning = (fidelity == FIDELITY_TUNABLE).then(|| {
                    let size = match inst.properties.get(&ukey!("Size")) {
                        Some(Variant::Vector3(v)) => [v.x, v.y, v.z],
                        _ => [1.0; 3],
                    };
                    TunedFor { size: size.map(f32::to_bits), precision: precision.map(f32::to_bits) }
                });
                let value = Value::Collision { fidelity, union: inst.class != "MeshPart", tuning };
                // (A part reads as Box without any data too, and the box may
                // belong around its mesh.)
                let done = same && fidelity != FIDELITY_BOX;
                values.push((cause, (!done).then_some(value), same));
            }
            let fluid = ukey!("FluidFidelity");
            let mut plain_airflow = None;
            if let Some(Variant::Enum(set)) = inst.properties.get(&fluid) {
                let (stored, mesh) = stored_airflow(inst);
                let set = set.to_u32();
                if set == PRECISE_AIRFLOW {
                    let done = stored == set && mesh;
                    let union = inst.class != "MeshPart";
                    values.push((fluid, (!done).then_some(Value::PreciseAirflow { union }), stored == set));
                } else {
                    values.push((fluid, None, true));
                    plain_airflow = (stored != set || mesh).then_some(set);
                }
            }
            let size = match inst.properties.get(&ukey!("InitialSize")) {
                Some(Variant::Vector3(v)) => Some([v.x, v.y, v.z]).filter(|v| v.iter().all(|x| *x > 0.0)),
                _ => None,
            };
            let name = inst.name.clone();
            if let Some(value) = plain_airflow {
                doc.amend_props(None, r, fluid, airflow(value, Vec::new()));
            }
            let mut retry = false;
            for (cause, value, same) in values {
                if let Some(value) = value {
                    let shape = Shape { mesh: mesh_uri(doc, r).unwrap_or_default(), size: size.map(|s| s.map(f32::to_bits)), value };
                    match edits.data(shape, all, folder.as_deref(), &mut self.game.assets) {
                        Lookup::Made(data) => {
                            // (A box that is right already keeps its data.)
                            let stored = doc.dom.get_by_ref(r).and_then(|i| i.properties.get(&data[0].0));
                            if cause == fluid || !same || stored != Some(&data[0].1) {
                                doc.amend_props(None, r, cause, data);
                            }
                        }
                        // Studio 0.751 leaves the CollisionFidelity alone too.
                        Lookup::Failed if !same => {
                            let property = value.property();
                            warnings.push(format!("{name}: its mesh can't be loaded, so its {property} doesn't change"));
                        }
                        Lookup::Failed => {}
                        waits => {
                            if all && matches!(waits, Lookup::Downloading) {
                                let property = value.property();
                                warnings.push(format!("{name}: its mesh is still downloading, so this save doesn't have its new {property}"));
                            }
                            retry = true;
                            continue;
                        }
                    }
                }
                if let Some(inst) = doc.dom.get_by_ref_mut(r) {
                    let [fidelity, precision] = value_keys();
                    if cause == fluid {
                        inst.properties.remove(&fluid);
                    } else {
                        inst.properties.remove(&fidelity);
                        inst.properties.remove(&precision);
                    }
                }
            }
            if retry {
                edits.parts.push(r);
            }
        }
        if edits.making.as_ref().is_some_and(|making| !making.wanted) {
            edits.making = None;
        }
        if edits.parts.is_empty() {
            edits.made.clear();
        }
        for warning in warnings {
            self.warn(warning);
        }
    }
}

#[cfg(test)]
mod tests {
    use rbx_dom_weak::types::{ContentId, Enum};
    use rbx_dom_weak::{ustr, InstanceBuilder};
    use rustudio_physics::physics_mesh::{
        self, Geometry, Pieces, FIDELITY_DEFAULT, FIDELITY_HULL, FIDELITY_PRECISE,
    };

    use super::*;

    const MESH: &str = "rbxtemp://test-collision-data-lprism";
    const OFF_CENTRE: &str = "rbxtemp://test-collision-data-lprism-off-centre";

    /// An L, centred on its part or 1.5 studs off.
    fn l_shape(id: &str) -> mesh::MeshData {
        let mut shape = mesh::parse(rustudio_physics::collision::l_prism_obj().as_bytes()).unwrap();
        let shift = (shape.min + shape.max) * if id == MESH { -0.5 } else { 0.5 };
        for p in shape.positions.iter_mut().chain([&mut shape.min, &mut shape.max]) {
            *p += shift;
        }
        shape
    }

    /// An editor on a saved place with an L-shaped MeshPart and an L-shaped
    /// union, both at Default, and a second MeshPart nobody changes.
    fn editor(ctx: &egui::Context) -> (crate::app::RustudioApp, [Ref; 2]) {
        editor_with(ctx, MESH)
    }

    fn editor_with(ctx: &egui::Context, id: &str) -> (crate::app::RustudioApp, [Ref; 2]) {
        for id in [MESH, OFF_CENTRE] {
            rustudio_core::assets::register_generated(id, mesh::encode_csgmdl_v5_from_mesh(&l_shape(id)).unwrap());
        }
        let shape = l_shape(id);
        let size = mesh::initial_size(&shape).unwrap();
        let data = stored_config(&shape, size, FIDELITY_DEFAULT, Tuning::default()).dom_properties();
        let part = |class: &str, name: &str| {
            // (At its own 2 studs Tunable would start with a single piece.)
            let [size, initial] = [size * 8.0, size].map(|v| Variant::Vector3(rustudio_core::math::rv3(v)));
            let part = InstanceBuilder::new(class).with_name(name).with_property("InitialSize", initial).with_property("Size", size);
            data.iter().cloned().fold(part, |part, (name, value)| part.with_property(name, value))
        };
        let mesh_part = |name| part("MeshPart", name).with_property("MeshId", Variant::ContentId(ContentId::from(id)));
        let solid = SharedString::new(mesh::encode_csgmdl_v5_from_mesh(&shape).unwrap());
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        doc.insert(ws, mesh_part("Mesh"));
        doc.insert(ws, mesh_part("Other"));
        doc.insert(ws, part("UnionOperation", "Union").with_property("MeshData2", Variant::SharedString(solid)));

        let mut harness = crate::app::Harness::test_empty();
        harness.no_plugins = true;
        harness.no_addons = true;
        let mut app = crate::app::RustudioApp::new_in(ctx, None, None, None, harness, false);
        app.ed.game.doc = reopened(&doc, false);
        app.ed.settle_collision_data(false);
        let parts = ["Mesh", "Union"].map(|name| find(&app.ed.game.doc, name));
        (app, parts)
    }

    fn reopened(doc: &Document, xml: bool) -> Document {
        Document::from_place_bytes(&doc.encode_all(xml).unwrap(), "saved".into()).unwrap()
    }

    fn find(doc: &Document, name: &str) -> Ref {
        doc.find_named(doc.workspace().unwrap(), name).unwrap()
    }

    fn set(ed: &mut crate::app::Editor, r: Ref, name: &str, value: Variant) {
        ed.game.doc.set_props(&format!("Set {name}"), vec![(r, ustr(name), value)], None);
        ed.settle_collision_data(true);
    }

    fn fidelity(doc: &Document, r: Ref) -> u32 {
        let Some(Variant::Enum(e)) = doc.prop(r, "CollisionFidelity") else { panic!("no CollisionFidelity") };
        e.to_u32()
    }

    fn precision(doc: &Document, r: Ref) -> f32 {
        let Some(Variant::Float32(p)) = doc.prop(r, "CollisionPrecision") else { panic!("no CollisionPrecision") };
        p
    }

    fn pieces(doc: &Document, r: Ref) -> std::sync::Arc<Pieces> {
        let Some(Geometry::Pieces(pieces)) = physics_mesh::of_part(doc, r) else { panic!("a box") };
        pieces
    }

    #[test]
    fn a_set_fidelity_is_there_when_the_place_is_opened_again() {
        let (mut app, parts) = editor(&egui::Context::default());
        let ed = &mut app.ed;
        for value in [FIDELITY_HULL, FIDELITY_BOX, FIDELITY_PRECISE, FIDELITY_TUNABLE, FIDELITY_DEFAULT] {
            for (r, name) in parts.into_iter().zip(["Mesh", "Union"]) {
                set(ed, r, "CollisionFidelity", Variant::Enum(Enum::from_u32(value)));
                for xml in [false, true] {
                    let saved = reopened(&ed.game.doc, xml);
                    let r = find(&saved, name);
                    assert_eq!(fidelity(&saved, r), value, "{name}, xml: {xml}");
                    // What the game collides with.
                    if value == FIDELITY_BOX {
                        assert!(matches!(physics_mesh::of_part(&saved, r), Some(Geometry::Block)), "{name}, xml: {xml}");
                    } else {
                        let pieces = pieces(&saved, r);
                        assert_eq!(pieces.fidelity, value, "{name}, xml: {xml}");
                        assert_eq!(pieces.hulls.len() == 1, value == FIDELITY_HULL, "{name} at {value}, xml: {xml}");
                    }
                    assert_eq!(fidelity(&saved, find(&saved, "Other")), FIDELITY_DEFAULT);
                }
            }
        }
    }

    /// Sets `value` the way `how` says: in Properties, or as a script does.
    fn choose(ed: &mut crate::app::Editor, how: &str, r: Ref, name: &str, value: u32) {
        let value = Variant::Enum(Enum::from_u32(value));
        if how == "Properties" {
            ed.set_in_properties(r, name, value);
            ed.settle_collision_data(true);
        } else {
            set(ed, r, name, value);
        }
    }

    /// As observed in Studio 0.751: a box around the mesh, which reads as Hull.
    #[test]
    fn box_on_a_mesh_that_isnt_centred_goes_around_the_mesh() {
        let (mut app, parts) = editor_with(&egui::Context::default(), OFF_CENTRE);
        let ed = &mut app.ed;
        let shape = l_shape(OFF_CENTRE);
        for how in ["Properties", "edit"] {
            for (r, name) in parts.into_iter().zip(["Mesh", "Union"]) {
                let data = |doc: &Document| doc.prop(r, "PhysicalConfigData");
                let (before, steps) = (data(&ed.game.doc), ed.game.doc.undo_len());
                choose(ed, how, r, "CollisionFidelity", FIDELITY_BOX);
                assert_eq!(ed.game.doc.undo_len(), steps + 1);
                for xml in [false, true] {
                    let saved = reopened(&ed.game.doc, xml);
                    let r = find(&saved, name);
                    assert_eq!(fidelity(&saved, r), FIDELITY_HULL, "{name}, {how}, xml: {xml}");
                    // What the game collides with.
                    let pieces = pieces(&saved, r);
                    let (lo, hi) = pieces.bounds().unwrap();
                    assert_eq!((pieces.hulls.len(), pieces.hulls[0].points.len()), (1, 8));
                    assert!(lo.abs_diff_eq(shape.min, 1e-4) && hi.abs_diff_eq(shape.max, 1e-4), "{name}: {lo} {hi}");
                }
                ed.game.doc.undo();
                ed.settle_collision_data(true);
                assert_eq!((fidelity(&ed.game.doc, r), data(&ed.game.doc)), (FIDELITY_DEFAULT, before));
            }
        }
    }

    #[test]
    fn empty_collision_data_is_a_box() {
        let (mut app, parts) = editor(&egui::Context::default());
        let ed = &mut app.ed;
        for (r, name) in parts.into_iter().zip(["Mesh", "Union"]) {
            ed.game.doc.set_prop_live(r, ustr("PhysicalConfigData"), Variant::SharedString(SharedString::new(Vec::new())));
            for xml in [false, true] {
                let saved = reopened(&ed.game.doc, xml);
                let r = find(&saved, name);
                assert_eq!(fidelity(&saved, r), FIDELITY_BOX, "{name}, xml: {xml}");
                assert!(matches!(physics_mesh::of_part(&saved, r), Some(Geometry::Block)), "{name}, xml: {xml}");
            }
            // It can be given data again.
            set(ed, r, "CollisionFidelity", Variant::Enum(Enum::from_u32(FIDELITY_HULL)));
            assert_eq!(pieces(&ed.game.doc, r).fidelity, FIDELITY_HULL);
        }
    }

    /// `r`'s FluidFidelity, and the corners and triangles stored for it.
    fn airflow_of(doc: &Document, r: Ref) -> (u32, Vec<glam::Vec3>, Vec<u32>) {
        let value = match doc.prop(r, "FluidFidelity") {
            Some(Variant::Enum(value)) => value.to_u32(),
            _ => 0,
        };
        let words: Vec<u32> = match doc.prop(r, "AeroMeshData") {
            Some(Variant::SharedString(data)) => data.data().as_chunks().0.iter().map(|b| u32::from_le_bytes(*b)).collect(),
            _ => Vec::new(),
        };
        if words.is_empty() {
            return (value, Vec::new(), Vec::new());
        }
        let (floats, triangles) = words[2..].split_at(words[1] as usize);
        assert_eq!((words[0], triangles[0] as usize), (1, triangles.len() - 1));
        let corners = floats.as_chunks().0.iter().map(|c: &[u32; 3]| glam::Vec3::from_array(c.map(f32::from_bits))).collect();
        (value, corners, triangles[1..].to_vec())
    }

    #[test]
    fn precise_airflow_is_stored_with_the_mesh_and_only_then() {
        for id in [MESH, OFF_CENTRE] {
            let (mut app, parts) = editor_with(&egui::Context::default(), id);
            let ed = &mut app.ed;
            let shape = l_shape(id);
            let none = (0, Vec::new(), Vec::new());
            for (how, (r, name)) in ["Properties", "edit"].into_iter().flat_map(|how| parts.into_iter().zip(["Mesh", "Union"]).map(move |p| (how, p))) {
                let steps = ed.game.doc.undo_len();
                choose(ed, how, r, "FluidFidelity", PRECISE_AIRFLOW);
                let precise = airflow_of(&ed.game.doc, r);
                for xml in [false, true] {
                    let saved = reopened(&ed.game.doc, xml);
                    let (value, corners, triangles) = airflow_of(&saved, find(&saved, name));
                    assert_eq!(value, PRECISE_AIRFLOW, "{name}, {how}, xml: {xml}");
                    // The mesh itself, where it is.
                    let used: Vec<_> = triangles.iter().map(|&i| corners[i as usize]).collect();
                    assert_eq!(used.len(), shape.positions.len());
                    assert!(used.iter().zip(&shape.positions).all(|(a, b)| a.abs_diff_eq(*b, 1e-4)), "{name}");
                    // (A union has one corner per place, a MeshPart those of
                    // its mesh: here each side has its own.)
                    let mut places = corners.clone();
                    places.sort_by(|a, b| a.to_array().partial_cmp(&b.to_array()).unwrap());
                    places.dedup();
                    assert_eq!((places.len(), corners.len() > 12), (12, name == "Mesh"));
                }
                // Another value drops the mesh, in the same step. (Properties
                // makes one step of two quick edits of a value.)
                choose(ed, "edit", r, "FluidFidelity", 1);
                for xml in [false, true] {
                    let saved = reopened(&ed.game.doc, xml);
                    assert_eq!(airflow_of(&saved, find(&saved, name)), (1, Vec::new(), Vec::new()), "{name}, {how}, xml: {xml}");
                }
                assert_eq!(ed.game.doc.undo_len(), steps + 2);
                let mut stepped = Vec::new();
                for undo in [true, true, false, false, true, true] {
                    if undo { ed.game.doc.undo() } else { ed.game.doc.redo() };
                    ed.settle_collision_data(false);
                    assert!(!ed.has_collision_edits());
                    stepped.push(airflow_of(&ed.game.doc, r));
                }
                let one = (1, Vec::new(), Vec::new());
                assert_eq!(stepped, [precise.clone(), none.clone(), precise.clone(), one, precise, none.clone()], "{name}, {how}");
            }
        }
    }

    /// A new MeshId: the airflow mesh is the new mesh's, in the same step, or
    /// there is none when that mesh can't be loaded.
    #[test]
    fn precise_airflow_follows_the_mesh_id() {
        let (mut app, [r, _]) = editor(&egui::Context::default());
        let ed = &mut app.ed;
        choose(ed, "edit", r, "FluidFidelity", PRECISE_AIRFLOW);
        let old = airflow_of(&ed.game.doc, r);
        for (id, value) in [(OFF_CENTRE, PRECISE_AIRFLOW), ("rbxtemp://test-collision-data-missing", 0)] {
            let steps = ed.game.doc.undo_len();
            ed.set_in_properties(r, "MeshId", Variant::ContentId(ContentId::from(id)));
            ed.settle_collision_data(true);
            assert_eq!(ed.game.doc.undo_len(), steps + 1);
            let new = airflow_of(&ed.game.doc, r);
            assert_eq!((new.0, new.1.is_empty()), (value, value == 0), "{id}");
            assert_ne!(new.1, old.1);
            ed.game.doc.undo();
            ed.settle_collision_data(true);
            assert_eq!(airflow_of(&ed.game.doc, r), old, "{id}");
        }
    }

    #[test]
    fn precision_of_a_tunable_part_is_saved_and_changes_its_pieces() {
        let (mut app, [part, _]) = editor(&egui::Context::default());
        let ed = &mut app.ed;
        // (as observed in Studio 0.751: only Tunable parts have one)
        set(ed, part, "CollisionPrecision", Variant::Float32(0.5));
        assert_eq!((fidelity(&ed.game.doc, part), precision(&ed.game.doc, part)), (FIDELITY_DEFAULT, 0.0));

        set(ed, part, "CollisionFidelity", Variant::Enum(Enum::from_u32(FIDELITY_TUNABLE)));
        let most = pieces(&ed.game.doc, part).hulls.len();
        assert!(most > 1);
        for (value, stored) in [(0.0, 0.0), (0.5, 128.0 / 255.0), (0.75, 191.0 / 255.0), (5.0, 1.0f32)] {
            set(ed, part, "CollisionPrecision", Variant::Float32(value));
            for xml in [false, true] {
                let saved = reopened(&ed.game.doc, xml);
                let r = find(&saved, "Mesh");
                assert_eq!((fidelity(&saved, r), precision(&saved, r)), (FIDELITY_TUNABLE, stored), "xml: {xml}");
            }
            let joined = ((most - 1) as f32 * (1.0 - stored.powi(3))).round() as usize;
            assert_eq!(pieces(&ed.game.doc, part).hulls.len(), most - joined, "at {value}");
        }
        assert_eq!(pieces(&ed.game.doc, part).hulls.len(), most);
    }

    #[test]
    fn undo_takes_the_collision_data_back_with_the_value() {
        let (mut app, parts) = editor(&egui::Context::default());
        let ed = &mut app.ed;
        for r in parts {
            let data = |doc: &Document| doc.prop(r, "PhysicalConfigData");
            let (before, steps) = (data(&ed.game.doc), ed.game.doc.undo_len());
            set(ed, r, "CollisionFidelity", Variant::Enum(Enum::from_u32(FIDELITY_HULL)));
            let after = data(&ed.game.doc);
            assert_ne!(before, after);
            assert_eq!(ed.game.doc.undo_len(), steps + 1);
            ed.game.doc.undo();
            ed.settle_collision_data(false);
            assert_eq!((fidelity(&ed.game.doc, r), data(&ed.game.doc)), (FIDELITY_DEFAULT, before));
            ed.game.doc.redo();
            ed.settle_collision_data(false);
            assert_eq!((fidelity(&ed.game.doc, r), data(&ed.game.doc)), (FIDELITY_HULL, after));
        }
    }

    /// Undo and a newer value end the work on the old one.
    #[test]
    fn a_value_that_is_gone_is_not_made_any_longer() {
        let (mut app, [part, _]) = editor(&egui::Context::default());
        let ed = &mut app.ed;
        let tunable = |ed: &mut crate::app::Editor, precision: f32| {
            let set = values(FIDELITY_TUNABLE, Some(precision)).map(|(name, value)| (part, name, value)).collect();
            ed.game.doc.set_props("Set CollisionFidelity", set, None);
            // (The first frame ends the old work, the next starts the new.)
            ed.settle_collision_data(false);
            ed.settle_collision_data(false);
            ed.collision_edits.making.as_ref().map(|making| making.stop.clone()).expect("a worker is on it")
        };
        ed.settle_collision_data(true);
        let old = tunable(ed, 0.5);
        let new = tunable(ed, 1.0);
        assert_eq!((old.load(Ordering::Relaxed), new.load(Ordering::Relaxed)), (true, false));
        ed.settle_collision_data(true);
        assert_eq!((fidelity(&ed.game.doc, part), precision(&ed.game.doc, part)), (FIDELITY_TUNABLE, 1.0));
    }

    /// Frames go on while the data is made; the parts get it when it is there.
    #[test]
    fn frames_finish_the_data_of_every_part() {
        let (mut app, parts) = editor(&egui::Context::default());
        let ed = &mut app.ed;
        let other = find(&ed.game.doc, "Other");
        let precise = Variant::Enum(Enum::from_u32(FIDELITY_PRECISE));
        let sets = parts.into_iter().chain([other]).map(|r| (r, ustr("CollisionFidelity"), precise.clone())).collect();
        ed.game.doc.set_props("Set CollisionFidelity", sets, None);
        let end = std::time::Instant::now() + std::time::Duration::from_secs(60);
        ed.settle_collision_data(false);
        while ed.has_collision_edits() {
            assert!(std::time::Instant::now() < end);
            std::thread::sleep(std::time::Duration::from_millis(5));
            ed.settle_collision_data(false);
        }
        let saved = reopened(&ed.game.doc, false);
        for name in ["Mesh", "Union", "Other"] {
            assert_eq!(pieces(&saved, find(&saved, name)).fidelity, FIDELITY_PRECISE, "{name}");
        }
    }

    /// An imported MeshPart, and one a tool creates, come with the value.
    #[test]
    fn a_part_inserted_with_a_fidelity_gets_its_data() {
        let (mut app, _) = editor(&egui::Context::default());
        let ed = &mut app.ed;
        let part = InstanceBuilder::new("MeshPart")
            .with_name("New")
            .with_property("MeshId", Variant::ContentId(ContentId::from(MESH)))
            .with_property("CollisionFidelity", Variant::Enum(Enum::from_u32(FIDELITY_DEFAULT)));
        let ws = ed.game.doc.workspace().unwrap();
        ed.game.doc.insert(ws, InstanceBuilder::new("Model").with_child(part));
        let steps = ed.game.doc.undo_len();
        ed.settle_collision_data(true);
        assert_eq!(ed.game.doc.undo_len(), steps);
        let saved = reopened(&ed.game.doc, false);
        assert!(pieces(&saved, find(&saved, "New")).hulls.len() > 1);
    }

    #[test]
    fn a_part_without_its_mesh_keeps_its_fidelity_and_says_so() {
        let (mut app, _) = editor(&egui::Context::default());
        let ed = &mut app.ed;
        let ws = ed.game.doc.workspace().unwrap();
        let r = ed.game.doc.insert(ws, InstanceBuilder::new("MeshPart").with_name("Empty"));
        for (property, value) in [("CollisionFidelity", FIDELITY_HULL), ("FluidFidelity", PRECISE_AIRFLOW)] {
            for how in ["Properties", "edit"] {
                choose(ed, how, r, property, value);
                assert_eq!(fidelity(&ed.game.doc, r), FIDELITY_BOX);
                assert_eq!(ed.game.doc.prop(r, "CollisionPrecision"), Some(Variant::Float32(0.0)));
                let says = format!("Empty: its mesh can't be loaded, so its {property} doesn't change");
                assert!(ed.game.log.iter().any(|line| line.text.contains(&says)), "{property}, {how}");
                ed.game.log.clear();
                for xml in [false, true] {
                    let saved = reopened(&ed.game.doc, xml);
                    assert_eq!(airflow_of(&saved, find(&saved, "Empty")).0, 0, "{property}, {how}, xml: {xml}");
                }
            }
        }
        // Box needs the mesh too: it may not be centred. This part, with its
        // data but without its mesh, stays as it is.
        let r = find(&ed.game.doc, "Other");
        ed.game.doc.set_prop_live(r, ustr("MeshId"), Variant::ContentId(ContentId::from("rbxtemp://test-collision-data-missing")));
        choose(ed, "edit", r, "CollisionFidelity", FIDELITY_BOX);
        assert_eq!(fidelity(&ed.game.doc, r), FIDELITY_DEFAULT);
    }

    /// The server of a live place takes only the data.
    #[test]
    fn team_create_gets_the_new_collision_data() {
        use crate::live_sync::{plan, LiveOp};
        let (mut app, parts) = editor(&egui::Context::default());
        let ed = &mut app.ed;
        let mut model = rustudio_net::model::LiveModel::new();
        for (id, r) in (0x20..).zip(parts) {
            model.bind_local(id, r);
        }
        let _ = ed.game.doc.marks_for(Reader::TeamCreate);
        for r in parts {
            set(ed, r, "CollisionFidelity", Variant::Enum(Enum::from_u32(FIDELITY_TUNABLE)));
            set(ed, r, "FluidFidelity", Variant::Enum(Enum::from_u32(PRECISE_AIRFLOW)));
        }
        let Marks::Some(marks) = ed.game.doc.marks_for(Reader::TeamCreate) else { panic!("the journal overflowed") };
        let plan = plan(&ed.game.doc, &mut model, &marks, &mut || Err("nothing is created".into()));
        assert!(plan.unsynced.is_empty(), "{:?}", plan.unsynced);
        for r in parts {
            for property in ["PhysicalConfigData", "AeroMeshData"] {
                let Some(Variant::SharedString(data)) = ed.game.doc.prop(r, property) else { panic!("no {property}") };
                assert!(!data.data().is_empty());
                let sent = plan.ops.iter().any(|op| {
                    matches!(op, LiveOp::Property { reference, name, value: rustudio_net::replicator::PropValue::SharedString(sent), .. }
                        if *reference == r && name == property && sent == data.data())
                });
                assert!(sent, "{property}: {:?}", plan.ops);
            }
        }
    }

    #[test]
    fn parts_are_queued_once_in_the_order_they_came() {
        let [a, b, c] = std::array::from_fn(|_| Ref::new());
        let mut queue = Queue::default();
        for r in [b, a, b, c, a] {
            queue.push(r);
        }
        assert_eq!(queue[..], [b, a, c]);
        assert_eq!(std::mem::take(&mut queue).parts, [b, a, c]);
        queue.push(a);
        assert_eq!(queue[..], [a]);
    }

    /// A part waiting on both collision data and precise airflow stays queued
    /// once per poll instead of doubling every frame.
    #[test]
    fn a_part_waiting_on_collision_and_airflow_is_queued_once() {
        let (mut app, [mesh_ref, _]) = editor(&egui::Context::default());
        let ed = &mut app.ed;
        ed.game.doc.set_prop_live(mesh_ref, ustr("CollisionFidelity"), Variant::Enum(Enum::from_u32(FIDELITY_PRECISE)));
        ed.game.doc.set_prop_live(mesh_ref, ustr("FluidFidelity"), Variant::Enum(Enum::from_u32(PRECISE_AIRFLOW)));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        for _ in 0..20 {
            ed.settle_collision_data(false);
            assert!(
                ed.collision_edits.parts.len() <= 1,
                "duplicate retry entries: {:?}",
                ed.collision_edits.parts
            );
            if !ed.has_collision_edits() {
                break;
            }
            if std::time::Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        ed.settle_collision_data(true);
        assert!(!ed.has_collision_edits());
        assert_eq!(fidelity(&ed.game.doc, mesh_ref), FIDELITY_PRECISE);
        let (mode, verts, indices) = airflow_of(&ed.game.doc, mesh_ref);
        assert_eq!(mode, PRECISE_AIRFLOW);
        assert!(!verts.is_empty() && !indices.is_empty());
    }
}
