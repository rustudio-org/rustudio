//! What a MeshPart's or union's stored collision data (`CSGPHS`, laid out in
//! rustudio-physics/src/csgphs.rs) says about its fidelity, and the mesh it
//! stores for FluidFidelity.UsePreciseGeometry.
//!
//! CollisionFidelity and CollisionPrecision are in no file, and Studio 0.751
//! ignores a CollisionFidelity in one: both are read from this data.

use rbx_dom_weak::types::Variant;
use rbx_dom_weak::Instance;

use crate::doc::Document;
use crate::mesh::MeshData;

const DEFAULT: u32 = 0;
const HULL: u32 = 1;
const BOX: u32 = 2;

/// The geometry type of `Enum.CollisionFidelity.Tunable`.
pub const TUNABLE_TYPE: u8 = 7;
/// Default of a union made in the editor.
pub const HALVED_TYPE: u8 = 6;

/// Enum.CollisionFidelity by geometry type, which says how the hulls were made.
pub fn fidelity_of(geometry_type: u8) -> Option<u32> {
    Some(match geometry_type {
        0 => BOX,
        1 => HULL,
        // 5: unions made by a running game.
        2 | 5 | HALVED_TYPE => DEFAULT,
        // 4: unions made by a running game.
        3 | 4 => 3,
        TUNABLE_TYPE => 4,
        _ => return None,
    })
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..)?.get(..4)?.try_into().ok()?))
}

/// Whether `hulls` (data before version 7) is one hull and nothing else.
fn is_one_hull(hulls: &[u8]) -> bool {
    let end = (|| {
        let bytes = |numbers: u32| (numbers as usize).checked_mul(4);
        let faces = bytes(u32_at(hulls, 40)?)?.checked_add(48)?;
        bytes(u32_at(hulls, faces)?)?.checked_add(faces)?.checked_add(4)
    })();
    end == Some(hulls.len())
}

/// Enum.CollisionFidelity and CollisionPrecision (0 but for Tunable) of `blob`.
pub fn read(blob: &[u8]) -> Option<(u32, f32)> {
    let rest = blob.strip_prefix(b"CSGPHS")?;
    let (version, rest) = (u32_at(rest, 0)?, &rest[4..]);
    // Before version 7 the hull count told a Hull from a decomposition.
    let by_count = |hulls: &[u8]| if is_one_hull(hulls) { HULL } else { DEFAULT };
    Some(match version {
        0 => (BOX, 0.0),
        3..=5 => (by_count(rest), 0.0),
        6 => (by_count(rest.get(40..)?), 0.0),
        7 => (fidelity_of(*rest.first()?)?, 0.0),
        8 => {
            let geometry_type = *rest.first()?;
            let precision = if geometry_type == TUNABLE_TYPE { *rest.get(1)? } else { 0 };
            (fidelity_of(geometry_type)?, f32::from(precision) / 255.0)
        }
        _ => return None,
    })
}

/// The CollisionFidelity and CollisionPrecision `inst`'s data was made for.
/// Without any data, or with empty data, it is a box.
pub fn stored_fidelity(doc: &Document, inst: &Instance) -> (u32, f32) {
    let config = match inst.properties.get(&crate::ukey!("PhysicalConfigData")) {
        Some(Variant::SharedString(s)) => Some(s.data()).filter(|data| !data.is_empty()),
        _ => None,
    };
    // Older files: PhysicsData, itself or a key.
    let old = || match inst.properties.get(&crate::ukey!("PhysicsData")) {
        Some(Variant::BinaryString(b)) => Some(b.as_ref()).filter(|b: &&[u8]| !b.is_empty()),
        _ => None,
    };
    let said = match config.or_else(old) {
        Some(key) if key.starts_with(b"CSGK") => crate::mesh::csg_dictionary_blob(doc, key).and_then(|data| read(&data)),
        Some(data) => read(data),
        None => None,
    };
    // (Data that can't be read is a box too.)
    said.unwrap_or((BOX, 0.0))
}

/// The AeroMeshData of a part with this mesh, as observed in Studio 0.751: u32
/// 1, a count and the corners as f32, a count and the triangles as u32, in the
/// mesh's own coordinates. A union has one corner per place, a MeshPart those
/// of its mesh file (split where the normal or texture changes), and the air
/// force depends on it a little. `size`: the part's InitialSize.
pub fn airflow_mesh(mesh: &MeshData, size: glam::Vec3, union: bool) -> Vec<u8> {
    let scale = size / (mesh.max - mesh.min).max(glam::Vec3::splat(1e-5));
    let mut index = std::collections::HashMap::new();
    let (mut corners, mut triangles) = (Vec::new(), Vec::new());
    for (n, triangle) in mesh.positions.as_chunks::<3>().0.iter().enumerate() {
        let t = [0, 1, 2].map(|k| {
            // (+ 0.0: -0 is the same place.)
            let p = (triangle[k] * scale + 0.0).to_array().map(f32::to_bits);
            let look = (!union).then(|| {
                let normal = mesh.normals.get(n * 3 + k).map(|v| v.to_array().map(f32::to_bits));
                (normal, mesh.uvs.get(n * 3 + k).map(|v| v.to_array().map(f32::to_bits)))
            });
            *index.entry((p, look)).or_insert_with(|| {
                corners.extend(p);
                corners.len() as u32 / 3 - 1
            })
        });
        if t[0] != t[1] && t[1] != t[2] && t[2] != t[0] {
            triangles.extend(t);
        }
    }
    let counted = |numbers: Vec<u32>| std::iter::once(numbers.len() as u32).chain(numbers);
    std::iter::once(1).chain(counted(corners)).chain(counted(triangles)).flat_map(u32::to_le_bytes).collect()
}
