//! Studio's stored collision geometry for MeshParts and unions:
//! `PhysicalConfigData`, a shared string holding a `CSGPHS` blob. Studio's
//! spatial queries (Raycast, Spherecast, Blockcast, Shapecast) and physics
//! use these convex pieces, not the render mesh: a Hull MeshPart's ray hits
//! the hull's bevels, a Default one meets its decomposition, a Box one its
//! box. The blob also says which CollisionFidelity the part has (the place
//! file has no CollisionFidelity property for these classes).
//!
//! csgphs.rs has the layouts. Corners are in the part's InitialSize space
//! centred on its CFrame: Size / InitialSize scales them.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use glam::{DVec3, Vec3};
use rapier3d::parry::{
    bounding_volume::{Aabb, BoundingSphere},
    mass_properties::MassProperties,
    math::{Pose, Vector},
    query::{PointProjection, PointQuery, Ray, RayCast, RayIntersection},
    shape::{CompositeShape, FeatureId, Shape, ShapeType, SharedShape, TypedShape},
};
use rbx_dom_weak::types::{Ref, SharedString, Variant, Vector3};
use rbx_dom_weak::ustr;

use rustudio_core::collision_data::{HALVED_TYPE, TUNABLE_TYPE};
use rustudio_core::doc::Document;

use crate::collision::Tuning;
use crate::split::tunable::Piece;

/// Enum.CollisionFidelity values.
pub const FIDELITY_DEFAULT: u32 = 0;
pub const FIDELITY_HULL: u32 = 1;
pub const FIDELITY_BOX: u32 = 2;
pub const FIDELITY_PRECISE: u32 = 3;
pub const FIDELITY_TUNABLE: u32 = 4;

/// A MeshPart's or union's mass data at density 1 and InitialSize.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MassProps {
    pub volume: f32,
    /// Centre of mass.
    pub cofm: Vec3,
    /// The inertia about it: xx, yy, zz.
    pub inertia_diags: Vec3,
    /// xy, xz, yz.
    pub inertia_off_diags: Vec3,
}

impl MassProps {
    /// What Studio uses for hulls without a volume.
    const FALLBACK: Self = Self { volume: 1.0, cofm: Vec3::ZERO, inertia_diags: Vec3::ONE, inertia_off_diags: Vec3::ZERO };

    /// Studio ignores the four values unless all are numbers and there is a volume.
    pub fn is_valid(&self) -> bool {
        self.volume.is_finite()
            && self.volume > 0.0
            && self.cofm.is_finite()
            && self.inertia_diags.is_finite()
            && self.inertia_off_diags.is_finite()
    }
}

/// One convex piece: its corners and its faces as outward planes (n·p ≤ d),
/// in the part's InitialSize space.
#[derive(Debug, Clone)]
pub struct Hull {
    pub points: Vec<Vec3>,
    pub planes: Vec<(Vec3, f32)>,
    pub lo: Vec3,
    pub hi: Vec3,
    /// No thickness (two opposite faces in one plane): Doorframe_a has
    /// such pieces. Rays crossing one hit it; a ray starting on one isn't
    /// inside it.
    pub flat: bool,
    /// The physics can make a shape of it as it is stored (a very thin one may only work
    /// once it is stretched).
    pub(crate) convex: bool,
}

/// `make` of each item, on the physics' threads when there are many. In order.
fn each<T: Send, R: Send>(items: Vec<T>, make: impl Fn(T) -> R + Send + Sync) -> Vec<R> {
    use rapier3d::rayon::{self, prelude::*};
    // A worker that waited here could pick up a job that needs these same pieces.
    match crate::physics::par_pool().filter(|_| items.len() >= 16 && rayon::current_thread_index().is_none()) {
        Some(pool) => pool.install(|| items.into_par_iter().map(make).collect()),
        None => items.into_iter().map(make).collect(),
    }
}

#[derive(Debug, Clone, Copy)]
struct BvhNode {
    lo: Vec3,
    hi: Vec3,
    /// Leaf: first index in `order`, count > 0. Inner: left child index (`first + 1` is right), count 0.
    first: u32,
    count: u32,
}

/// Compact flat BVH over a slice of `(lo, hi)` bounds in `InitialSize` space,
/// accelerating rays and overlap queries against high-piece `CSGPHS` meshes.
#[derive(Debug, Default)]
pub struct PieceBvh {
    nodes: Vec<BvhNode>,
    order: Vec<u32>,
}

impl PieceBvh {
    /// Index the bounds in slice order; visits return the original indices.
    pub fn build(bounds: &[(Vec3, Vec3)]) -> Self {
        const LEAF: usize = 4;
        let n = bounds.len();
        if n == 0 {
            return Self::default();
        }
        let mut order: Vec<u32> = (0..n as u32).collect();
        let centers: Vec<Vec3> = bounds.iter().map(|(lo, hi)| (*lo + *hi) * 0.5).collect();
        let mut nodes = Vec::with_capacity(2 * n / LEAF + 1);
        nodes.push(BvhNode { lo: Vec3::ZERO, hi: Vec3::ZERO, first: 0, count: n as u32 });
        let mut stack = vec![0usize];
        while let Some(i) = stack.pop() {
            let (first, count) = (nodes[i].first as usize, nodes[i].count as usize);
            let (mut lo, mut hi) = (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY));
            let (mut clo, mut chi) = (lo, hi);
            for &k in &order[first..first + count] {
                let (blo, bhi) = bounds[k as usize];
                let c = centers[k as usize];
                lo = lo.min(blo);
                hi = hi.max(bhi);
                clo = clo.min(c);
                chi = chi.max(c);
            }
            nodes[i].lo = lo;
            nodes[i].hi = hi;
            if count <= LEAF {
                continue;
            }
            let ext = chi - clo;
            let axis = if ext.x >= ext.y && ext.x >= ext.z {
                0
            } else if ext.y >= ext.z {
                1
            } else {
                2
            };
            if ext[axis] <= 0.0 {
                continue;
            }
            let mid = count / 2;
            order[first..first + count].select_nth_unstable_by(mid, |a, b| {
                centers[*a as usize][axis].total_cmp(&centers[*b as usize][axis])
            });
            let left = nodes.len();
            nodes.push(BvhNode { lo, hi, first: first as u32, count: mid as u32 });
            nodes.push(BvhNode { lo, hi, first: (first + mid) as u32, count: (count - mid) as u32 });
            nodes[i].first = left as u32;
            nodes[i].count = 0;
            stack.push(left);
            stack.push(left + 1);
        }
        Self { nodes, order }
    }

    /// Visits every item index whose node AABB overlaps `[qlo, qhi]`.
    /// `visit` returns `true` to stop early.
    pub fn walk_aabb(&self, qlo: Vec3, qhi: Vec3, mut visit: impl FnMut(usize) -> bool) {
        if self.nodes.is_empty() {
            return;
        }
        let mut stack = [0u32; 64];
        let mut sp = 1usize;
        while sp > 0 {
            sp -= 1;
            let nd = self.nodes[stack[sp] as usize];
            if nd.hi.x < qlo.x || nd.lo.x > qhi.x
                || nd.hi.y < qlo.y || nd.lo.y > qhi.y
                || nd.hi.z < qlo.z || nd.lo.z > qhi.z
            {
                continue;
            }
            if nd.count > 0 {
                for &k in &self.order[nd.first as usize..(nd.first + nd.count) as usize] {
                    if visit(k as usize) {
                        return;
                    }
                }
            } else if sp + 2 <= stack.len() {
                stack[sp] = nd.first;
                stack[sp + 1] = nd.first + 1;
                sp += 2;
            } else {
                for &k in &self.order {
                    if visit(k as usize) {
                        return;
                    }
                }
                return;
            }
        }
    }

    /// Visits every item index whose node AABB intersects the ray `lo + t*ld`
    /// with `t in [0, *best_t]` (expanded by `pad`). `visit` may tighten `*best_t`.
    fn walk_ray(
        &self,
        lo: Vec3,
        ld: Vec3,
        pad: f32,
        best_t: &mut f32,
        mut visit: impl FnMut(usize, &mut f32),
    ) {
        if self.nodes.is_empty() {
            return;
        }
        let inv = Vec3::new(
            if ld.x.abs() >= 1e-12 { 1.0 / ld.x } else { f32::INFINITY },
            if ld.y.abs() >= 1e-12 { 1.0 / ld.y } else { f32::INFINITY },
            if ld.z.abs() >= 1e-12 { 1.0 / ld.z } else { f32::INFINITY },
        );
        let hit_node = |nd: &BvhNode, max_t: f32| -> Option<f32> {
            let (mut a, mut b) = (0.0f32, max_t);
            for k in 0..3 {
                let nlo = nd.lo[k] - pad;
                let nhi = nd.hi[k] + pad;
                if ld[k].abs() < 1e-12 {
                    if lo[k] < nlo || lo[k] > nhi {
                        return None;
                    }
                } else {
                    let t1 = (nlo - lo[k]) * inv[k];
                    let t2 = (nhi - lo[k]) * inv[k];
                    a = a.max(t1.min(t2));
                    b = b.min(t1.max(t2));
                }
            }
            (a <= b).then_some(a)
        };
        let mut stack = [0u32; 64];
        let mut sp = 1usize;
        while sp > 0 {
            sp -= 1;
            let nd = self.nodes[stack[sp] as usize];
            if hit_node(&nd, *best_t).is_none() {
                continue;
            }
            if nd.count > 0 {
                for &k in &self.order[nd.first as usize..(nd.first + nd.count) as usize] {
                    visit(k as usize, best_t);
                }
            } else if sp + 2 <= stack.len() {
                let l = nd.first as usize;
                let r = l + 1;
                let hl = hit_node(&self.nodes[l], *best_t);
                let hr = hit_node(&self.nodes[r], *best_t);
                match (hl, hr) {
                    (Some(tl), Some(tr)) => {
                        if tl <= tr {
                            stack[sp] = r as u32;
                            stack[sp + 1] = l as u32;
                        } else {
                            stack[sp] = l as u32;
                            stack[sp + 1] = r as u32;
                        }
                        sp += 2;
                    }
                    (Some(_), None) => {
                        stack[sp] = l as u32;
                        sp += 1;
                    }
                    (None, Some(_)) => {
                        stack[sp] = r as u32;
                        sp += 1;
                    }
                    (None, None) => {}
                }
            } else {
                for &k in &self.order {
                    visit(k as usize, best_t);
                }
                return;
            }
        }
    }
}

/// A part's decoded collision geometry.
#[derive(Debug)]
pub struct Pieces {
    /// Shape cache keys must not alias a live world's geometry after a place change.
    pub(super) id: u64,
    /// Enum.CollisionFidelity the blob was made for.
    pub fidelity: u32,
    /// The data's own mass, for a part without `Unscaled*` properties (None:
    /// version 8, which leaves it to the part).
    pub mass: Option<MassProps>,
    pub hulls: Vec<Hull>,
    /// Explicit triangles (flat extra hulls + 3-vertex/coplanar hulls).
    pub tris: Vec<[Vec3; 3]>,
    pub hull_bvh: PieceBvh,
    pub tri_bvh: PieceBvh,
}

impl PartialEq for Pieces {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Pieces {
    /// Tight `(lo, hi)` bounds of all convex hulls and explicit triangles in `InitialSize` space.
    pub fn bounds(&self) -> Option<(Vec3, Vec3)> {
        let mut lo = Vec3::splat(f32::INFINITY);
        let mut hi = Vec3::splat(f32::NEG_INFINITY);
        let mut any = false;
        if let Some(root) = self.hull_bvh.nodes.first() {
            lo = lo.min(root.lo);
            hi = hi.max(root.hi);
            any = true;
        } else {
            for h in &self.hulls {
                lo = lo.min(h.lo);
                hi = hi.max(h.hi);
                any = true;
            }
        }
        if let Some(root) = self.tri_bvh.nodes.first() {
            lo = lo.min(root.lo);
            hi = hi.max(root.hi);
            any = true;
        } else {
            for t in &self.tris {
                for &v in t {
                    lo = lo.min(v);
                    hi = hi.max(v);
                }
                any = true;
            }
        }
        (any && lo.is_finite() && hi.is_finite()).then_some((lo, hi))
    }

    /// Tight `(lo, hi)` bounds of the solid convex hulls used for dynamic
    /// colliders (excluding flat/degenerate pieces), scaled by `scale`.
    pub fn solid_hull_bounds(&self, scale: Vec3) -> Option<(Vec3, Vec3)> {
        let mut lo = Vec3::splat(f32::INFINITY);
        let mut hi = Vec3::splat(f32::NEG_INFINITY);
        let mut any = false;
        for h in &self.hulls {
            if !h.flat && h.points.len() >= 4 {
                for &p in &h.points {
                    let q = p * scale;
                    lo = lo.min(q);
                    hi = hi.max(q);
                }
                any = true;
            }
        }
        (any && lo.is_finite() && hi.is_finite()).then_some((lo, hi))
    }
}

/// What a PhysicalConfigData blob says.
#[derive(Debug, Clone)]
pub enum Geometry {
    /// Box fidelity: the part's box.
    Block,
    Pieces(Arc<Pieces>),
}

impl Geometry {
    pub fn fidelity(&self) -> u32 {
        match self {
            Geometry::Block => FIDELITY_BOX,
            Geometry::Pieces(p) => p.fidelity,
        }
    }
}

/// The outward face planes of a convex point set (parry's hull), or the
/// points back when they have none.
fn hull_of(points: Vec<Vec3>) -> Result<Hull, Vec<Vec3>> {
    /// Planes compared with each new one, so that a file with a huge hull
    /// can't stall the load. Below it nothing changes.
    const COMPARED: usize = 4096;
    if points.len() < 4 {
        return Err(points);
    }
    let pts: Vec<_> = points.iter().map(|p| rapier3d::prelude::Vector::new(p.x, p.y, p.z)).collect();
    let Ok(Ok((verts, faces))) =
        rustudio_core::crash::recoverable(|| rapier3d::parry::transformation::try_convex_hull(&pts))
    else {
        return Err(points);
    };
    let v: Vec<Vec3> = verts.iter().map(|p| Vec3::new(p.x, p.y, p.z)).collect();
    let centre = v.iter().copied().sum::<Vec3>() / v.len() as f32;
    let mut planes: Vec<(Vec3, f32)> = Vec::with_capacity(faces.len());
    for f in &faces {
        let [a, b, c] = f.map(|i| v[i as usize]);
        let mut n = (b - a).cross(c - a);
        if n.length_squared() < 1e-14 {
            continue;
        }
        n = n.normalize();
        if n.dot(centre - a) > 0.0 {
            n = -n;
        }
        let d = n.dot(a);
        // Coplanar triangles give the same plane once.
        let d_tol = 1e-5 * d.abs().max(1.0);
        if !planes.iter().rev().take(COMPARED).any(|(m, e)| m.dot(n) > 1.0 - 1e-5 && (e - d).abs() < d_tol) {
            planes.push((n, d));
        }
    }
    if planes.is_empty() {
        return Err(points);
    }
    let lo = points.iter().copied().fold(Vec3::splat(f32::MAX), Vec3::min);
    let hi = points.iter().copied().fold(Vec3::splat(f32::MIN), Vec3::max);
    let flat = planes.len() <= COMPARED
        && planes
            .iter()
            .any(|(n, d)| planes.iter().any(|(m, e)| n.dot(*m) < -1.0 + 1e-5 && (d + e).abs() < 1e-4));
    let convex = rustudio_core::crash::recoverable(|| rapier3d::parry::shape::ConvexPolyhedron::from_convex_mesh(verts, &faces))
        .is_ok_and(|shape| shape.is_some());
    Ok(Hull { points, planes, lo, hi, flat, convex })
}

/// Projects a coplanar 4+ vertex hull onto its plane, orders its vertices
/// around their centroid, and appends fan triangles to `out`.
fn push_coplanar_fan(pts: &[Vec3], out: &mut Vec<[Vec3; 3]>) {
    if pts.len() < 3 {
        return;
    }
    let c = pts.iter().copied().sum::<Vec3>() / pts.len() as f32;
    let mut normal = Vec3::ZERO;
    for i in 1..pts.len() - 1 {
        let n = (pts[i] - pts[0]).cross(pts[i + 1] - pts[0]);
        if n.length_squared() > normal.length_squared() {
            normal = n;
        }
    }
    let Some(n) = normal.try_normalize() else {
        return;
    };
    let ref_axis = if n.x.abs() < 0.9 { Vec3::X } else { Vec3::Y };
    let u = n.cross(ref_axis).normalize();
    let v = n.cross(u);
    let mut ordered: Vec<(f32, Vec3)> = pts
        .iter()
        .map(|&p| {
            let d = p - c;
            (d.dot(v).atan2(d.dot(u)), p)
        })
        .collect();
    ordered.sort_by(|a, b| a.0.total_cmp(&b.0));
    let p0 = ordered[0].1;
    for w in ordered[1..].windows(2) {
        out.push([p0, w[0].1, w[1].1]);
    }
}

/// Decodes `CSGPHS` data of any version Studio reads (csgphs.rs).
pub fn decode(blob: &[u8]) -> Result<Geometry, String> {
    let Some(data) = crate::csgphs::read(blob)? else {
        return Ok(Geometry::Block);
    };
    // Studio takes the stored values when they are valid, else the hulls' own.
    let mass = (data.version < 8).then(|| {
        data.mass.filter(MassProps::is_valid).unwrap_or_else(|| {
            let corners = |h: &crate::csgphs::RawHull| h.faces.as_flattened().iter().map(|&i| h.points[i as usize]).collect::<Vec<_>>();
            let tris: Vec<Vec3> = data.hulls.iter().flat_map(corners).collect();
            integrate_closed_mesh_mass_props(&tris, &[]).map_or(MassProps::FALLBACK, |(volume, cofm, inertia_diags, inertia_off_diags)| {
                MassProps { volume, cofm, inertia_diags, inertia_off_diags }
            })
        })
    });
    let fidelity = data.fidelity;
    let mut hulls = Vec::with_capacity(data.hulls.len());
    let mut tris = Vec::new();
    for (hull, faces) in each(data.hulls, |h| (hull_of(h.points), h.faces)) {
        let points = match hull {
            Ok(hull) if !hull.flat || faces.is_empty() => {
                hulls.push(hull);
                continue;
            }
            Ok(flat) => flat.points,
            Err(points) => points,
        };
        if !faces.is_empty() {
            tris.extend(faces.iter().map(|f| f.map(|i| points[i as usize])));
        } else if points.len() == 3 {
            // Studio encodes thin single-triangle pieces (e.g. terrain sheets in
            // PreciseConvexDecomposition) as 3-vertex Edgebreaker hulls (0 C's,
            // 2 double-sided faces). Keep them in `tris` so rays, sweeps,
            // overlaps, and anchored physics colliders all see them.
            tris.push([points[0], points[1], points[2]]);
        } else {
            // Coplanar 4+ vertex hull that 3D convex_hull couldn't triangulate.
            push_coplanar_fan(&points, &mut tris);
        }
    }
    if hulls.is_empty() && tris.is_empty() {
        return Err("no hulls".into());
    }
    let hull_bounds: Vec<(Vec3, Vec3)> = hulls.iter().map(|h| (h.lo, h.hi)).collect();
    let tri_bounds: Vec<(Vec3, Vec3)> = tris
        .iter()
        .map(|t| (t[0].min(t[1]).min(t[2]), t[0].max(t[1]).max(t[2])))
        .collect();
    let hull_bvh = PieceBvh::build(&hull_bounds);
    let tri_bvh = PieceBvh::build(&tri_bounds);
    static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let id = NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    Ok(Geometry::Pieces(Arc::new(Pieces { id, fidelity, mass, hulls, tris, hull_bvh, tri_bvh })))
}

#[derive(Default)]
struct Registry {
    /// Blob hash → decoded geometry.
    by_blob: HashMap<Vec<u8>, Geometry>,
    /// (Document, part) → the same for a part that has PhysicsData, which has
    /// no hash of its own, and the `physics_data_revision` it was found at.
    by_part: HashMap<(u64, Ref), (u64, Geometry)>,
    /// (id, Size / InitialSize bits, Size bits) → the sweep shapes.
    shapes: HashMap<(u64, [u32; 3], [u32; 3]), Arc<Vec<rapier3d::prelude::SharedShape>>>,
    /// (id, Size / InitialSize bits) → unshrunk per-hull SharedShapes (1:1 with `Pieces.hulls`) for GetPartsInPart overlaps.
    overlap_hulls: HashMap<(u64, [u32; 3]), Arc<Vec<Option<rapier3d::prelude::SharedShape>>>>,
    /// Keep sizes of a live mesh sharing one template even when the size cache rolls over.
    fixed_compounds: HashMap<u64, std::sync::Weak<FixedCompound>>,
}

fn registry() -> &'static Mutex<Registry> {
    static C: OnceLock<Mutex<Registry>> = OnceLock::new();
    C.get_or_init(Default::default)
}

impl Registry {
    /// The geometry of `data`, read once per `key`.
    fn read(&mut self, key: &[u8], data: &[u8], name: &str) -> Geometry {
        if let Some(found) = self.by_blob.get(key) {
            return found.clone();
        }
        let g = decode(data).unwrap_or_else(|e| {
            let text = format!("Invalid mesh collision data - reverting to box collisions: {name} ({e})");
            rustudio_core::studio_content::post(false, text);
            Geometry::Block
        });
        self.by_blob.insert(key.to_vec(), g.clone());
        g
    }
}

/// A part's collision geometry from its stored data (decoded once per
/// distinct blob), or
/// None when it has no data (or is no MeshPart or union). As in Studio the
/// data is PhysicalConfigData, else an older file's PhysicsData, which can be
/// a key into CSGDictionaryService; a part whose data can't be read collides
/// as its box. Cheap enough to ask per ray or step.
pub fn of_part(d: &Document, r: Ref) -> Option<Geometry> {
    let inst = d.dom.get_by_ref(r)?;
    if let Some(Variant::SharedString(s)) = inst.properties.get(&rustudio_core::ukey!("PhysicalConfigData")) {
        if !s.data().is_empty() {
            return Some(registry().lock().ok()?.read(s.hash().as_bytes(), s.data(), &inst.name));
        }
    }
    let data: &[u8] = match inst.properties.get(&rustudio_core::ukey!("PhysicsData")) {
        Some(Variant::BinaryString(b)) => b.as_ref(),
        _ => &[],
    };
    if data.is_empty() {
        // Not stored: the class default, a box. Stored empty: a box too (as
        // observed in Studio 0.751), unless a set CollisionFidelity still
        // waits for its data.
        return match d.prop(r, "PhysicalConfigData")? {
            Variant::SharedString(s) if !s.data().is_empty() => Some(Geometry::Block),
            _ => (!inst.properties.contains_key(&rustudio_core::ukey!("CollisionFidelity"))).then_some(Geometry::Block),
        };
    }
    let mut reg = registry().lock().ok()?;
    if let Some((revision, found)) = reg.by_part.get(&(d.id, r)) {
        if *revision == d.physics_data_revision {
            return Some(found.clone());
        }
    }
    let found = if data.starts_with(b"CSGK") {
        match rustudio_core::mesh::csg_dictionary_blob(d, data) {
            Some(stored) => {
                let s = rbx_dom_weak::types::SharedString::new(stored);
                reg.read(s.hash().as_bytes(), s.data(), &inst.name)
            }
            // A client can still get it.
            None => Geometry::Block,
        }
    } else {
        let s = rbx_dom_weak::types::SharedString::new(data.to_vec());
        reg.read(s.hash().as_bytes(), data, &inst.name)
    };
    reg.by_part.insert((d.id, r), (d.physics_data_revision, found.clone()));
    Some(found)
}

/// The pieces stretched by `scale` (to a part of `size`) and pulled
/// in towards their middle by SWEEP_SHRINK, as parry shapes (convex hulls, then the explicit
/// triangles) in the part's space, for sweeps; cached.
pub fn shapes(p: &Pieces, scale: Vec3, size: Vec3) -> Option<Arc<Vec<rapier3d::prelude::SharedShape>>> {
    use rapier3d::prelude::{SharedShape, Vector};
    let key = (p.id, scale.to_array().map(f32::to_bits), size.to_array().map(f32::to_bits));
    if let Some(s) = registry().lock().ok()?.shapes.get(&key) {
        return Some(s.clone());
    }
    let half = size * 0.5;
    let pull = Vec3::select(half.cmpgt(Vec3::splat(SWEEP_SHRINK)), (half - SWEEP_SHRINK) / half, Vec3::ZERO);
    let middle = p.bounds().map_or(Vec3::ZERO, |(lo, hi)| (lo + hi) * 0.5 * scale);
    let v = |q: Vec3| {
        let q = middle + (q * scale - middle) * pull;
        Vector::new(q.x, q.y, q.z)
    };
    let mut out: Vec<SharedShape> = p
        .hulls
        .iter()
        .filter_map(|h| crate::collision::convex_piece(&h.points.iter().map(|q| v(*q)).collect::<Vec<_>>()))
        .map(SharedShape::new)
        .collect();
    out.extend(p.tris.iter().map(|t| SharedShape::triangle(v(t[0]), v(t[1]), v(t[2]))));
    let out = Arc::new(out);
    let mut reg = registry().lock().ok()?;
    let cap = if cfg!(any(target_os = "ios", target_os = "android")) { 256 } else { 4096 };
    if reg.shapes.len() > cap {
        reg.shapes.clear();
    }
    reg.shapes.insert(key, out.clone());
    Some(out)
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum ColliderKind {
    Moving,
    Fixed,
    Touch,
    TouchTemplate,
}

type ColliderShapeKey = (u64, [u32; 3], ColliderKind);
static COLLIDER_SHAPES: OnceLock<Mutex<HashMap<ColliderShapeKey, Option<rapier3d::prelude::SharedShape>>>> =
    OnceLock::new();

/// Drops cached Rapier collider & sweep shapes derived from `PhysicalConfigData`
/// under mobile/iOS memory pressure (rebuilt on demand).
pub fn clear_shape_caches() {
    if let Some(cache) = COLLIDER_SHAPES.get() {
        if let Ok(mut c) = cache.lock() {
            c.clear();
        }
    }
    if let Ok(mut reg) = registry().lock() {
        reg.shapes.clear();
        reg.overlap_hulls.clear();
    }
}

/// Drops all `PhysicalConfigData` caches including decoded convex pieces.
/// Live worlds and queries hold their own references to the pieces they use.
pub fn clear_all_caches() {
    if let Some(cache) = COLLIDER_SHAPES.get() {
        if let Ok(mut c) = cache.lock() {
            c.clear();
        }
    }
    if let Ok(mut reg) = registry().lock() {
        *reg = Registry::default();
    }
}

/// Cached unshrunk parry convex-hull shapes stretched by `scale`, indexed 1:1
/// with `Pieces.hulls`, for BVH-accelerated overlap queries (`GetPartsInPart`).
pub fn overlap_hull_shapes(
    p: &Pieces,
    scale: Vec3,
) -> Option<Arc<Vec<Option<rapier3d::prelude::SharedShape>>>> {
    use rapier3d::prelude::{SharedShape, Vector};
    let s = scale.abs().max(Vec3::splat(1e-6));
    let key = (p.id, s.to_array().map(f32::to_bits));
    if let Some(cached) = registry().lock().ok()?.overlap_hulls.get(&key) {
        return Some(cached.clone());
    }
    let v = |q: Vec3| Vector::new(q.x * s.x, q.y * s.y, q.z * s.z);
    let out: Vec<Option<SharedShape>> = p
        .hulls
        .iter()
        .map(|h| {
            let pts: Vec<Vector> = h.points.iter().map(|q| v(*q)).collect();
            crate::collision::convex_piece(&pts).map(SharedShape::new)
        })
        .collect();
    let out = Arc::new(out);
    let mut reg = registry().lock().ok()?;
    let cap = if cfg!(any(target_os = "ios", target_os = "android")) { 256 } else { 4096 };
    if reg.overlap_hulls.len() > cap {
        reg.overlap_hulls.clear();
    }
    reg.overlap_hulls.insert(key, out.clone());
    Some(out)
}

/// Studio's Spherecast / Blockcast / Shapecast meet a part's pieces pulled
/// in towards the part's centre: each axis scaled by (half − 0.05) / half,
/// half being the part's half size on that axis (a Hull TrimWall 2 studs
/// wide: a sphere stops at x = 0.95 where the ray meets x = 1, at its 20-stud
/// end at 9.95; its 45° bevel moves only 0.0045, and the contact on the
/// bevel's corner is the scaled corner (0.869, 1.0) of (0.915, 1.05)).
/// Rays meet the pieces as stored.
pub const SWEEP_SHRINK: f32 = 0.05;

/// A ray (world origin, unit direction, length) against a part's pieces
/// (part pose `xf`, stretched by `scale`): the nearest piece it enters, as
/// (distance, world normal). A ray that starts inside any piece misses the
/// whole part, as it misses a box it starts in (Studio: from inside one of
/// Doorframe_a's pieces a ray passes the pieces beside it).
pub fn ray(p: &Pieces, xf: &rustudio_core::math::Xform, scale: Vec3, o: Vec3, dir: Vec3, len: f32) -> Option<(f32, Vec3)> {
    let inv = xf.rot.transpose();
    let s = scale.max(Vec3::splat(1e-6));
    let s_d = s.as_dvec3();
    let inv_d = inv.as_dmat3();
    let lo_d = (inv_d * (o - xf.pos).as_dvec3()) / s_d;
    let ld_d = (inv_d * dir.as_dvec3()) / s_d;
    let lo = lo_d.as_vec3();
    let ld = ld_d.as_vec3();
    let bvh_pad = 1e-4_f32.max(lo.abs().max_element() * 1e-5);
    let aabb_pad = Vec3::splat(bvh_pad);
    // On a piece's surface counts as inside (Studio: from a point on a
    // PlanterCenter piece's face the ray passes the whole union).
    let mut started_inside = false;
    p.hull_bvh.walk_aabb(lo - aabb_pad, lo + aabb_pad, |idx| {
        let h = &p.hulls[idx];
        if !h.flat
            && lo.cmpge(h.lo - aabb_pad).all()
            && lo.cmple(h.hi + aabb_pad).all()
            && h.planes.iter().all(|(n, d)| {
                let tol = 1e-5 * f64::from(d.abs().max(1.0));
                n.as_dvec3().dot(lo_d) <= f64::from(*d) + tol
            })
        {
            started_inside = true;
            true
        } else {
            false
        }
    });
    if started_inside {
        return None;
    }
    let mut best: Option<(f32, Vec3)> = None;
    let mut best_t = len;
    let ld_world_len = (ld_d * s_d).length();
    p.hull_bvh.walk_ray(lo, ld, bvh_pad, &mut best_t, |idx, bt| {
        let h = &p.hulls[idx];
        let mut enter = f64::NEG_INFINITY;
        let mut exit = f64::INFINITY;
        let mut enter_idx: Option<usize> = None;
        for (pi, (n, d)) in h.planes.iter().enumerate() {
            let nd = n.as_dvec3();
            let denom = nd.dot(ld_d);
            let dist = f64::from(*d) - nd.dot(lo_d);
            if denom.abs() < 1e-12 {
                if dist < 0.0 {
                    enter = f64::INFINITY;
                    break;
                }
                continue;
            }
            let t = dist / denom;
            if denom < 0.0 {
                if t > enter {
                    enter = t;
                    enter_idx = Some(pi);
                }
            } else if t < exit {
                exit = t;
            }
        }
        // Only touching an edge or corner (no length inside) is a miss;
        // crossing a flat piece is a hit.
        let chord = (exit - enter) * ld_world_len;
        let enter_f32 = enter as f32;
        if enter.is_finite()
            && enter >= 0.0
            && (h.flat || chord > 1e-4)
            && enter_f32 <= *bt
            && best.is_none_or(|b| enter_f32 < b.0)
        {
            // The faces entered there: through an edge or corner, their
            // normals summed (as Studio does for a box's). Comparing hit
            // distance `t` in f64 avoids f32 cancellation when `lo` is
            // magnified by large `InitialSize / Size` (e.g. cm-imported FBX
            // stair ramps).
            let t_tol = 1e-5 * enter.abs().max(1.0);
            let mut n_sum = DVec3::ZERO;
            for (n, d) in &h.planes {
                let nd = n.as_dvec3();
                let denom = nd.dot(ld_d);
                if denom < -1e-12 {
                    let t = (f64::from(*d) - nd.dot(lo_d)) / denom;
                    if (enter - t).abs() <= t_tol {
                        n_sum += (nd / s_d).normalize_or_zero();
                    }
                }
            }
            if n_sum.length_squared() < 1e-12 {
                if let Some(pi) = enter_idx {
                    n_sum = (h.planes[pi].0.as_dvec3() / s_d).normalize_or_zero();
                }
            }
            best = Some((enter_f32, (xf.rot * n_sum.as_vec3()).normalize_or_zero()));
            *bt = enter_f32;
        }
    });
    p.tri_bvh.walk_ray(lo, ld, bvh_pad, &mut best_t, |idx, bt| {
        let t = &p.tris[idx];
        let (t0, t1, t2) = (t[0].as_dvec3(), t[1].as_dvec3(), t[2].as_dvec3());
        let (e1, e2) = (t1 - t0, t2 - t0);
        let q = ld_d.cross(e2);
        let det = e1.dot(q);
        if det.abs() < 1e-12 {
            return;
        }
        let inv_det = 1.0 / det;
        let sv = lo_d - t0;
        let u = sv.dot(q) * inv_det;
        if !(0.0..=1.0).contains(&u) {
            return;
        }
        let r = sv.cross(e1);
        let w = ld_d.dot(r) * inv_det;
        if w < 0.0 || u + w > 1.0 {
            return;
        }
        let dist = (e2.dot(r) * inv_det) as f32;
        if dist >= 0.0 && dist <= *bt && best.is_none_or(|b| dist < b.0) {
            let mut n = e1.cross(e2);
            if n.dot(ld_d) > 0.0 {
                n = -n;
            }
            let wn = (n / s_d).normalize_or_zero().as_vec3();
            best = Some((dist, (xf.rot * wn).normalize_or_zero()));
            *bt = dist;
        }
    });
    best
}

// Only the bounds of the pieces until a detailed query needs their topology.
// A thin hull may only succeed after stretching.
struct FixedCompound {
    pieces: Arc<Pieces>,
    bounds: OnceLock<Option<Aabb>>,
    unit: OnceLock<SharedShape>,
}

impl FixedCompound {
    fn hulls(&self) -> Vec<Option<rapier3d::parry::shape::ConvexPolyhedron>> {
        each(self.solid().collect(), |h| {
            let points: Vec<_> = h.points.iter().map(|v| Vector::new(v.x, v.y, v.z)).collect();
            crate::collision::convex_piece(&points)
        })
    }

    fn solid(&self) -> impl Iterator<Item = &Hull> {
        self.pieces.hulls.iter().filter(|h| !h.flat && h.points.len() >= 4)
    }

    fn bounds(&self) -> Option<Aabb> {
        *self.bounds.get_or_init(|| {
            let mut bounds = Aabb::new_invalid();
            let mut solids = 0;
            for hull in self.solid() {
                if !hull.convex {
                    return None;
                }
                bounds.take_point(Vector::new(hull.lo.x, hull.lo.y, hull.lo.z));
                bounds.take_point(Vector::new(hull.hi.x, hull.hi.y, hull.hi.z));
                solids += 1;
            }
            if solids == 0 || solids + self.pieces.tris.len() < 2 {
                return None;
            }
            for v in self.pieces.tris.iter().flatten() {
                bounds.take_point(Vector::new(v.x, v.y, v.z));
            }
            Some(bounds)
        })
    }

    fn unit(&self) -> &SharedShape {
        self.unit.get_or_init(|| {
            let hulls = self.hulls().into_iter().map(|h| SharedShape::new(h.expect("validated fixed hull")));
            let tris = self.pieces.tris.iter().map(|t| {
                let [a, b, c] = t.map(|v| Vector::new(v.x, v.y, v.z));
                SharedShape::triangle(a, b, c)
            });
            SharedShape::compound(hulls.chain(tris).map(|s| (Pose::IDENTITY, s)).collect())
        })
    }
}

#[derive(Clone)]
struct ScaledCompound {
    source: Arc<FixedCompound>,
    bounds: Aabb,
    scale: Vector,
    scaled: OnceLock<SharedShape>,
}

impl ScaledCompound {
    fn for_mesh(pieces: &Arc<Pieces>, scale: Vector) -> Option<SharedShape> {
        let source = {
            let mut reg = registry().lock().ok()?;
            let slot = reg.fixed_compounds.entry(pieces.id).or_default();
            slot.upgrade().unwrap_or_else(|| {
                let source = Arc::new(FixedCompound {
                    pieces: pieces.clone(),
                    bounds: OnceLock::new(),
                    unit: OnceLock::new(),
                });
                *slot = Arc::downgrade(&source);
                source
            })
        };
        let bounds = source.bounds()?.scaled(scale);
        Some(SharedShape::new(Self { source, bounds, scale, scaled: OnceLock::new() }))
    }

    fn resolve(&self) -> &dyn Shape {
        if self.scale == Vector::ONE {
            return self.source.unit().as_ref();
        }
        self.scaled.get_or_init(|| {
            // Only convex polyhedra and triangles, both exactly scalable.
            SharedShape(self.source.unit().scale_dyn(self.scale, 0).expect("scalable stored compound").into())
        }).as_ref()
    }
}

impl Shape for ScaledCompound {
    fn compute_local_aabb(&self) -> Aabb {
        self.bounds
    }

    fn compute_local_bounding_sphere(&self) -> BoundingSphere {
        self.compute_local_aabb().bounding_sphere()
    }

    fn clone_dyn(&self) -> Box<dyn Shape> {
        Box::new(self.clone())
    }

    fn scale_dyn(&self, scale: Vector, subdivisions: u32) -> Option<Box<dyn Shape>> {
        self.resolve().scale_dyn(scale, subdivisions)
    }

    fn mass_properties(&self, density: f32) -> MassProperties {
        self.resolve().mass_properties(density)
    }

    fn shape_type(&self) -> ShapeType {
        ShapeType::Compound
    }

    fn as_typed_shape(&self) -> TypedShape<'_> {
        self.resolve().as_typed_shape()
    }

    fn as_composite_shape(&self) -> Option<&(dyn CompositeShape + Sync)> {
        self.resolve().as_composite_shape()
    }

    fn ccd_thickness(&self) -> f32 {
        self.resolve().ccd_thickness()
    }

    fn ccd_angular_thickness(&self) -> f32 {
        self.resolve().ccd_angular_thickness()
    }
}

/// A ray meets the unstretched pieces at the same time when it is squeezed as they are. Most
/// parts of a place are only ever met by rays: they need no pieces of their own.
impl RayCast for ScaledCompound {
    fn cast_local_ray_and_get_normal(&self, ray: &Ray, max: f32, solid: bool) -> Option<RayIntersection> {
        let squeezed = Ray::new(ray.origin / self.scale, ray.dir / self.scale);
        let unit = self.source.unit();
        let mut hit = unit.cast_local_ray_and_get_normal(&squeezed, max, solid)?;
        if solid && hit.time_of_impact == 0.0 {
            // From inside, a solid's normal is the ray's own direction, which doesn't stretch as a
            // face's does. The two can look the same, so start a little further back: from there
            // a ray that began on the surface meets its face first.
            let back = 1e-4 * squeezed.origin.abs().max_element().max(1.0) / squeezed.dir.length();
            let behind = Ray::new(squeezed.origin - squeezed.dir * back, squeezed.dir);
            match unit.cast_local_ray_and_get_normal(&behind, 2.0 * back, true) {
                Some(face) if face.time_of_impact > 0.0 => hit.normal = face.normal,
                _ => {
                    hit.normal = -ray.dir.normalize();
                    return Some(hit);
                }
            }
        }
        hit.normal = (hit.normal / self.scale).normalize_or_zero();
        Some(hit)
    }
}

impl PointQuery for ScaledCompound {
    fn project_local_point(&self, point: Vector, solid: bool) -> PointProjection {
        self.resolve().project_local_point(point, solid)
    }

    fn project_local_point_and_get_feature(&self, point: Vector) -> (PointProjection, FeatureId) {
        self.resolve().project_local_point_and_get_feature(point)
    }

    fn contains_local_point(&self, point: Vector) -> bool {
        self.resolve().contains_local_point(point)
    }
}

/// Physics' collider from the stored pieces, stretched by
/// `scale` (Size / InitialSize): Studio's own convex pieces (its physics
/// collides with these, not with a decomposition of the render mesh), as a
/// compound; flat pieces and the explicit triangles are left out of a
/// moving part (they hold no volume), an anchored one (`fixed`) keeps the
/// triangles (a union's thin skins are stored that way: a test place's graveyard island
/// ground has some). With `touch_only`, one reduced hull for touch events. Cached.
pub fn collider_shape(p: &Arc<Pieces>, scale: Vec3, touch_only: bool, fixed: bool) -> Option<rapier3d::prelude::SharedShape> {
    let kind = if touch_only { ColliderKind::Touch } else if fixed { ColliderKind::Fixed } else { ColliderKind::Moving };
    cached_collider(p, scale, kind)
}

fn cached_collider(p: &Arc<Pieces>, scale: Vec3, kind: ColliderKind) -> Option<SharedShape> {
    let key = (p.id, scale.to_array().map(f32::to_bits), kind);
    let cache = COLLIDER_SHAPES.get_or_init(Default::default);
    if let Some(s) = cache.lock().ok()?.get(&key) {
        return s.clone();
    }
    let s = Vector::new(scale.x, scale.y, scale.z);
    let v = |q: &Vec3| Vector::new(q.x, q.y, q.z) * s;
    let solid = p.hulls.iter().enumerate().filter(|(_, h)| !h.flat && h.points.len() >= 4);
    // A positive stretch preserves hull topology. Reuse the InitialSize hulls
    // across part sizes, but retry on scaled points if a thin hull failed there.
    let stretch = scale != Vec3::ONE && scale.is_finite() && scale.min_element() > 0.0;
    let scaled = |unit: &SharedShape| unit.as_convex_polyhedron()?.clone().scaled(s).map(SharedShape::new);
    let fixed = kind == ColliderKind::Fixed;
    let deferred = if fixed && (stretch || scale == Vec3::ONE) && !p.hulls.is_empty() && p.hulls.len() + p.tris.len() > 1 {
        ScaledCompound::for_mesh(p, s)
    } else {
        None
    };
    let shape = if matches!(kind, ColliderKind::Touch | ColliderKind::TouchTemplate) {
        // Reduce after stretching: a nonuniform scale changes which vertices
        // are extreme. Only the reusable template needs the full hull.
        let unit = if stretch { cached_collider(p, Vec3::ONE, ColliderKind::TouchTemplate) } else { None };
        let hull = unit.as_ref().and_then(scaled).or_else(|| {
            let mut all: Vec<Vector> = solid.flat_map(|(_, h)| h.points.iter().map(v)).collect();
            if all.is_empty() && !p.tris.is_empty() {
                all = p.tris.iter().flatten().map(v).collect();
            }
            crate::collision::convex_piece(&all).map(SharedShape::new)
        });
        if kind == ColliderKind::Touch {
            hull.as_ref().map(crate::collision::touch_hull_uncached)
        } else {
            hull
        }
    } else if deferred.is_some() {
        deferred
    } else {
        let unit = if stretch && !p.hulls.is_empty() { overlap_hull_shapes(p, Vec3::ONE) } else { None };
        let mut parts: Vec<(Pose, SharedShape)> = solid
            .filter_map(|(i, h)| {
                unit.as_ref().and_then(|shapes| shapes[i].as_ref()).and_then(scaled)
                    .or_else(|| crate::collision::convex_piece(&h.points.iter().map(v).collect::<Vec<_>>()).map(SharedShape::new))
            })
            .map(|s| (Pose::IDENTITY, s))
            .collect();
        if fixed && !p.tris.is_empty() {
            // Parry forbids nesting a composite shape (TriMesh) inside a Compound:
            // use a TriMesh only when there are no solid hulls alongside it, and
            // primitive Triangles when combined with convex hulls in one Compound.
            if parts.is_empty() && p.tris.len() > 1 {
                let mut verts = Vec::with_capacity(p.tris.len() * 3);
                let mut indices = Vec::with_capacity(p.tris.len());
                for t in &p.tris {
                    let base = verts.len() as u32;
                    verts.push(v(&t[0]));
                    verts.push(v(&t[1]));
                    verts.push(v(&t[2]));
                    indices.push([base, base + 1, base + 2]);
                }
                if let Ok(tm) = SharedShape::trimesh(verts, indices) {
                    parts.push((Pose::IDENTITY, tm));
                } else {
                    parts.extend(p.tris.iter().map(|t| {
                        (Pose::IDENTITY, SharedShape::triangle(v(&t[0]), v(&t[1]), v(&t[2])))
                    }));
                }
            } else {
                parts.extend(p.tris.iter().map(|t| {
                    (Pose::IDENTITY, SharedShape::triangle(v(&t[0]), v(&t[1]), v(&t[2])))
                }));
            }
        } else if !fixed && parts.is_empty() && !p.tris.is_empty() {
            let all: Vec<Vector> = p.tris.iter().flatten().map(v).collect();
            if let Some(hull) = crate::collision::convex_piece(&all) {
                parts.push((Pose::IDENTITY, SharedShape::new(hull)));
            }
        }
        match parts.len() {
            0 => None,
            1 => parts.pop().map(|(_, s)| s),
            _ => Some(SharedShape::compound(parts)),
        }
    };
    if let Ok(mut c) = cache.lock() {
        let cap = if cfg!(any(target_os = "ios", target_os = "android")) { 256 } else { 4096 };
        if c.len() > cap {
            c.clear();
        }
        c.insert(key, shape.clone());
    }
    shape
}

/// Enum.CollisionFidelity of a MeshPart / union: the property when set,
/// else what its PhysicalConfigData was made for (Studio derives it from
/// the blob: the file doesn't store the property).
pub fn fidelity(d: &Document, r: Ref) -> Option<u32> {
    if let Some(Variant::Enum(e)) = d.dom.get_by_ref(r).and_then(|i| i.properties.get(&rbx_dom_weak::ustr("CollisionFidelity"))) {
        return Some(e.to_u32());
    }
    of_part(d, r).map(|g| g.fidelity())
}

/// InitialSize → Size scale for the pieces (a flat axis keeps 1).
pub fn scale(initial: Vec3, size: Vec3) -> Vec3 {
    // Physics scales from the physical size (clamped to [0.05, 2048] per axis),
    // not the visual 0.001 minimum.
    let phys = size.clamp(Vec3::splat(0.05), Vec3::splat(2048.0));
    let s = |i: f32, z: f32| if i.abs() > 1e-5 { z / i } else { 1.0 };
    Vec3::new(s(initial.x, phys.x), s(initial.y, phys.y), s(initial.z, phys.z))
}

/// A one-hull blob: a 2×2×2 cube encoded as Studio does (8 vertices,
/// 12 triangles, 23 CLERS bits from Laser Tag's Trim_Kit_A blob).
///
/// Precomputed Roblox `TriangleMeshPart` physical data (`PhysicalConfigData`
/// `CSGPHS` v8 blob plus the four `Unscaled*` mass/inertia properties in
/// `InitialSize` space).
#[derive(Debug, Clone)]
pub struct PhysicalConfig {
    pub data: Vec<u8>,
    pub unscaled_volume: f32,
    pub unscaled_cofm: Vec3,
    pub unscaled_vol_inertia_diags: Vec3,
    pub unscaled_vol_inertia_off_diags: Vec3,
}

impl PhysicalConfig {
    /// Volume, centre of mass and inertia, where they are known.
    fn set_mass(&mut self, mass: Option<(f32, Vec3, Vec3, Vec3)>) {
        if let Some((volume, cofm, diags, off_diags)) = mass {
            self.unscaled_volume = volume;
            self.unscaled_cofm = cofm;
            self.unscaled_vol_inertia_diags = diags;
            self.unscaled_vol_inertia_off_diags = off_diags;
        }
    }

    /// The CollisionFidelity Roblox reads from this data.
    pub fn fidelity(&self) -> u32 {
        rustudio_core::collision_data::read(&self.data).map_or(FIDELITY_BOX, |(fidelity, _)| fidelity)
    }

    /// Returns the 5 DOM property pairs (`PhysicalConfigData` + `Unscaled*`).
    pub fn dom_properties(&self) -> [(rbx_dom_weak::Ustr, Variant); 5] {
        [
            (ustr("PhysicalConfigData"), Variant::SharedString(SharedString::new(self.data.clone()))),
            (ustr("UnscaledVolume"), Variant::Float32(self.unscaled_volume)),
            (
                ustr("UnscaledCofm"),
                Variant::Vector3(Vector3::new(self.unscaled_cofm.x, self.unscaled_cofm.y, self.unscaled_cofm.z)),
            ),
            (
                ustr("UnscaledVolInertiaDiags"),
                Variant::Vector3(Vector3::new(
                    self.unscaled_vol_inertia_diags.x,
                    self.unscaled_vol_inertia_diags.y,
                    self.unscaled_vol_inertia_diags.z,
                )),
            ),
            (
                ustr("UnscaledVolInertiaOffDiags"),
                Variant::Vector3(Vector3::new(
                    self.unscaled_vol_inertia_off_diags.x,
                    self.unscaled_vol_inertia_off_diags.y,
                    self.unscaled_vol_inertia_off_diags.z,
                )),
            ),
        ]
    }
}

pub(crate) const BOX_BLOB: &[u8] = b"CSGPHS\0\0\0\0BLOCK";

/// Encodes a Box-fidelity `PhysicalConfigData` (`CSGPHS\0\0\0\0BLOCK`).
pub fn encode_block() -> Vec<u8> {
    BOX_BLOB.to_vec()
}

/// Builds a `PhysicalConfig` for `CollisionFidelity.Box` at `initial_size`.
pub fn build_box_physical_config(initial_size: Vec3) -> PhysicalConfig {
    let s = initial_size.max(Vec3::splat(0.05));
    let vol = s.x * s.y * s.z;
    let diags = Vec3::new(s.y * s.y + s.z * s.z, s.x * s.x + s.z * s.z, s.x * s.x + s.y * s.y) * (vol / 12.0);
    PhysicalConfig {
        data: encode_block(),
        unscaled_volume: vol,
        unscaled_cofm: Vec3::ZERO,
        unscaled_vol_inertia_diags: diags,
        unscaled_vol_inertia_off_diags: Vec3::ZERO,
    }
}

/// `CollisionFidelity.Box` of a part of `initial_size` whose mesh reaches from
/// `lo` to `hi`. As observed in Studio 0.751, a mesh that isn't centred on its
/// part gets a box around the mesh, stored as (and from then on) a Hull.
pub fn box_config(lo: Vec3, hi: Vec3, initial_size: Vec3) -> PhysicalConfig {
    let mut config = build_box_physical_config(initial_size);
    let centre = (lo + hi) * 0.5;
    let off = centre.length_squared();
    if off > 1e-5 * (1.0 + off) {
        let corners = (0..8).map(|i| Vec3::select(glam::BVec3::new(i & 1 != 0, i & 2 != 0, i & 4 != 0), hi, lo)).collect();
        if let Ok(data) = encode_hulls(FIDELITY_HULL, &[corners]) {
            config.data = data;
            config.unscaled_cofm = centre;
        }
    }
    config
}

struct CanonicalHull {
    verts: Vec<Vec3>,
    faces: Vec<[usize; 3]>,
}

impl CanonicalHull {
    /// A piece of a mesh that is `stretch` times as big as the stored one.
    fn of(piece: &Piece, stretch: Vec3) -> CanonicalHull {
        CanonicalHull {
            verts: piece.points.iter().map(|p| *p / stretch).collect(),
            // (With each triangle started here, the corners are stored in the same
            // order as in Studio's files.)
            faces: piece.triangles.iter().map(|&[a, b, c]| [c, a, b].map(|i| i as usize)).collect(),
        }
    }
}

fn canonicalize_hull(points: &[Vec3]) -> Option<CanonicalHull> {
    if points.len() < 4 {
        return None;
    }
    let pts: Vec<_> = points
        .iter()
        .filter(|p| p.is_finite())
        .map(|p| rapier3d::prelude::Vector::new(p.x, p.y, p.z))
        .collect();
    if pts.len() < 4 {
        return None;
    }
    let Ok(Ok((raw_verts, raw_faces))) =
        rustudio_core::crash::recoverable(|| rapier3d::parry::transformation::try_convex_hull(&pts))
    else {
        return None;
    };
    if raw_faces.len() < 4 {
        return None;
    }
    // Compact only vertices referenced by non-degenerate faces.
    let mut remap = vec![usize::MAX; raw_verts.len()];
    let mut verts: Vec<Vec3> = Vec::new();
    let mut faces: Vec<[usize; 3]> = Vec::with_capacity(raw_faces.len());
    for f in &raw_faces {
        let [a, b, c] = f.map(|i| {
            let p = raw_verts[i as usize];
            Vec3::new(p.x, p.y, p.z)
        });
        if (b - a).cross(c - a).length_squared() < 1e-14 {
            continue;
        }
        let mut idx = [0usize; 3];
        for k in 0..3 {
            let old = f[k] as usize;
            if remap[old] == usize::MAX {
                let p = raw_verts[old];
                remap[old] = verts.len();
                verts.push(Vec3::new(p.x, p.y, p.z));
            }
            idx[k] = remap[old];
        }
        if idx[0] != idx[1] && idx[1] != idx[2] && idx[0] != idx[2] {
            faces.push(idx);
        }
    }
    if verts.len() < 4 || faces.len() < 4 {
        return None;
    }
    // Ensure consistent outward CCW winding relative to the centroid.
    let centre = verts.iter().copied().sum::<Vec3>() / verts.len() as f32;
    for f in &mut faces {
        let [a, b, c] = [verts[f[0]], verts[f[1]], verts[f[2]]];
        if (b - a).cross(c - a).dot(a - centre) < 0.0 {
            f.swap(1, 2);
        }
    }
    Some(CanonicalHull { verts, faces })
}

/// Rossignac Edgebreaker CLERS encoder for a closed genus-0 triangulated hull.
/// Returns `(ordered_vertices, clers_bits)` where `ordered_vertices.len() == hull.verts.len()`,
/// or None when it can't take the hull: more than two triangles share an edge (a
/// flat hull's two sides divided alike), or a corner has no triangle.
fn edgebreaker_encode(hull: &CanonicalHull) -> Option<(Vec<Vec3>, Vec<u8>)> {
    let n_tri = hull.faces.len();
    let n_vert = hull.verts.len();
    let n_corners = n_tri * 3;
    let mut cv = vec![0usize; n_corners];
    let mut half_edges: HashMap<(usize, usize), usize> = HashMap::with_capacity(n_corners);
    let mut manifold = true;
    for (ti, f) in hull.faces.iter().enumerate() {
        for k in 0..3 {
            let c = ti * 3 + k;
            cv[c] = f[k];
            let edge = (f[(k + 1) % 3], f[(k + 2) % 3]);
            if half_edges.insert(edge, c).is_some() {
                return None;
            }
        }
    }
    let mut opp = vec![usize::MAX; n_corners];
    for (ti, f) in hull.faces.iter().enumerate() {
        for k in 0..3 {
            let c = ti * 3 + k;
            let twin = (f[(k + 2) % 3], f[(k + 1) % 3]);
            if let Some(&oc) = half_edges.get(&twin) {
                opp[c] = oc;
            } else {
                manifold = false;
            }
        }
    }
    // Studio unpacks a triangle's corners as the new one, then the two of the
    // edge it came over, and goes on over the edge opposite the second.
    let next = |c: usize| (c / 3) * 3 + (c + 1) % 3;
    let prev = |c: usize| (c / 3) * 3 + (c + 2) % 3;

    if manifold && n_tri > 0 {
        let mut tri_vis = vec![false; n_tri];
        let mut vert_vis = vec![false; n_vert];
        let mut ordered = Vec::with_capacity(n_vert);
        let mut bits = Vec::with_capacity(n_tri * 2);

        // Initial triangle 0 (emits 3 vertices, no CLERS symbol).
        tri_vis[0] = true;
        for c in 0..3 {
            let v = cv[c];
            vert_vis[v] = true;
            ordered.push(hull.verts[v]);
        }

        let mut stack: Vec<usize> = vec![opp[1]];
        while let Some(mut c) = stack.pop() {
            loop {
                let t = c / 3;
                if tri_vis[t] {
                    break;
                }
                tri_vis[t] = true;
                let v = cv[c];
                let r = opp[next(c)];
                let l = opp[prev(c)];
                if !vert_vis[v] {
                    // C = 0
                    vert_vis[v] = true;
                    ordered.push(hull.verts[v]);
                    bits.push(0);
                    c = r;
                } else {
                    let r_vis = tri_vis[r / 3];
                    let l_vis = tri_vis[l / 3];
                    match (r_vis, l_vis) {
                        (true, true) => {
                            // E = 111
                            bits.extend_from_slice(&[1, 1, 1]);
                            break;
                        }
                        (true, false) => {
                            // R = 101
                            bits.extend_from_slice(&[1, 0, 1]);
                            c = l;
                        }
                        (false, true) => {
                            // L = 110
                            bits.extend_from_slice(&[1, 1, 0]);
                            c = r;
                        }
                        (false, false) => {
                            // S = 100
                            bits.extend_from_slice(&[1, 0, 0]);
                            stack.push(l);
                            c = r;
                        }
                    }
                }
            }
        }
        if ordered.len() == n_vert && tri_vis.iter().all(|&x| x) {
            return Some((ordered, bits));
        }
    }

    None
}

fn pack_clers_words(bits: &[u8]) -> Vec<u8> {
    let nbits = bits.len();
    let nwords = nbits.div_ceil(32);
    let mut words = vec![0u32; nwords];
    for (i, &b) in bits.iter().enumerate() {
        if b != 0 {
            let w = i / 32;
            let k = if w + 1 < nwords || nbits % 32 == 0 { 32 } else { nbits % 32 };
            words[w] |= 1u32 << (k - 1 - i % 32);
        }
    }
    let mut out = Vec::with_capacity(nwords * 4);
    for w in words {
        out.extend_from_slice(&w.to_le_bytes());
    }
    out
}

/// The geometry type of the data for a fidelity other than Box.
fn geometry_type(fidelity: u32) -> u8 {
    match fidelity {
        FIDELITY_HULL => 1,
        FIDELITY_PRECISE => 3,
        FIDELITY_TUNABLE => TUNABLE_TYPE,
        _ => 2, // FIDELITY_DEFAULT
    }
}

/// Encodes convex hulls (in `InitialSize` space) into a `CSGPHS` v8 blob.
pub fn encode_hulls(fidelity: u32, hulls: &[Vec<Vec3>]) -> Result<Vec<u8>, String> {
    let canonical: Vec<CanonicalHull> = hulls.iter().filter_map(|pts| canonicalize_hull(pts)).collect();
    if fidelity == FIDELITY_BOX {
        return Ok(encode_block());
    }
    // (`hulls` are all the pieces: precision 1.)
    encode_canonical(geometry_type(fidelity), 1.0, &canonical)
}

/// The block for the hulls Edgebreaker can't take (csgphs.rs): their triangles
/// and corners as they are.
fn encode_extra(hulls: &[&CanonicalHull]) -> Vec<u8> {
    if hulls.is_empty() {
        return Vec::new();
    }
    // (`CanonicalHull::of` turned the triangles.)
    let indices = hulls.iter().map(|h| h.faces.iter().flat_map(|&[c, a, b]| [a, b, c].map(|i| i as u32)).collect::<Vec<u32>>());
    let corners = hulls.iter().map(|h| h.verts.iter().flat_map(|p| p.to_array().map(f32::to_bits)).collect::<Vec<u32>>());
    let mut block = Vec::new();
    for lists in [indices.collect::<Vec<_>>(), corners.collect()] {
        let mut ends = vec![0];
        ends.extend(lists.iter().scan(0, |end, list| {
            *end += list.len() as u32;
            Some(*end)
        }));
        let words = std::iter::once(ends.len() as u32).chain(ends).chain(lists.into_iter().flatten());
        block.extend(words.flat_map(u32::to_le_bytes));
    }
    block
}

/// `precision`: CollisionPrecision, which only Tunable has.
fn encode_canonical(geometry_type: u8, precision: f32, canonical: &[CanonicalHull]) -> Result<Vec<u8>, String> {
    if canonical.is_empty() {
        return Err("no valid convex hulls to encode".into());
    }
    let mut nhull = 0u32;
    let mut extra: Vec<&CanonicalHull> = Vec::new();
    let mut all_verts: Vec<Vec3> = Vec::new();
    let mut all_bits: Vec<u8> = Vec::new();
    let mut ntri = 0u32;
    let mut max_verts = 0u32;
    let mut max_tris = 0u32;
    let (mut lo, mut hi) = (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY));
    for h in canonical {
        for &p in &h.verts {
            lo = lo.min(p);
            hi = hi.max(p);
        }
        let Some((ordered, bits)) = edgebreaker_encode(h) else {
            extra.push(h);
            continue;
        };
        nhull += 1;
        let nv = ordered.len() as u32;
        let nt = h.faces.len() as u32;
        max_verts = max_verts.max(nv);
        max_tris = max_tris.max(nt);
        ntri += nt;
        all_verts.extend(ordered);
        all_bits.extend(bits);
    }
    let nvert = all_verts.len() as u32;
    let nbits = all_bits.len() as u32;
    let clers_words = pack_clers_words(&all_bits);
    let clers_bytes = clers_words.len() as u32;
    let vert_bytes = nvert * 12;
    let extra = encode_extra(&extra);

    let mut raw = Vec::with_capacity(36 + 24 + extra.len() + clers_words.len() + vert_bytes as usize);
    for v in [nhull, nvert, ntri, max_verts, max_tris, extra.len() as u32, nbits, clers_bytes, vert_bytes] {
        raw.extend_from_slice(&v.to_le_bytes());
    }
    for v in [lo.x, lo.y, lo.z, hi.x, hi.y, hi.z] {
        raw.extend_from_slice(&v.to_bits().to_le_bytes());
    }
    raw.extend_from_slice(&extra);
    raw.extend_from_slice(&clers_words);
    for p in &all_verts {
        raw.extend_from_slice(&p.x.to_bits().to_le_bytes());
        raw.extend_from_slice(&p.y.to_bits().to_le_bytes());
        raw.extend_from_slice(&p.z.to_bits().to_le_bytes());
    }

    // (In one go: Studio needs the size, which a streamed frame leaves out.)
    let compressed = zstd::bulk::compress(&raw, 3)
        .map_err(|e| format!("CSGPHS zstd encode failed: {e}"))?;
    let mut blob = Vec::with_capacity(12 + compressed.len());
    blob.extend_from_slice(b"CSGPHS");
    blob.extend_from_slice(&8u32.to_le_bytes());
    let precision = if geometry_type == TUNABLE_TYPE { (precision * 255.0).round() as u8 } else { 0 };
    blob.extend_from_slice(&[geometry_type, precision]);
    blob.extend_from_slice(&compressed);
    Ok(blob)
}

/// Exact f64 tetrahedral volume, center of mass, and volume-inertia tensor
/// about the combined center of mass (Roblox convention: `I_ij = -∫(x_i-c_i)(x_j-c_j) dV`).
fn integrate_hulls_mass_props(hulls: &[CanonicalHull], fallback_size: Vec3) -> (f32, Vec3, Vec3, Vec3) {
    let mut total_vol = 0.0f64;
    let mut weighted_c = DVec3::ZERO;
    // Second-moment covariance about origin: C_ij = ∫ x_i x_j dV
    let mut c_xx = 0.0f64;
    let mut c_yy = 0.0f64;
    let mut c_zz = 0.0f64;
    let mut c_xy = 0.0f64;
    let mut c_xz = 0.0f64;
    let mut c_yz = 0.0f64;

    for h in hulls {
        for f in &h.faces {
            let v0 = h.verts[f[0]].as_dvec3();
            let v1 = h.verts[f[1]].as_dvec3();
            let v2 = h.verts[f[2]].as_dvec3();
            let dv = v0.dot(v1.cross(v2)) / 6.0;
            if dv.abs() < 1e-18 {
                continue;
            }
            total_vol += dv;
            let s = v0 + v1 + v2;
            weighted_c += s * (dv * 0.25);
            let k = dv / 20.0;
            c_xx += k * (s.x * s.x + v0.x * v0.x + v1.x * v1.x + v2.x * v2.x);
            c_yy += k * (s.y * s.y + v0.y * v0.y + v1.y * v1.y + v2.y * v2.y);
            c_zz += k * (s.z * s.z + v0.z * v0.z + v1.z * v1.z + v2.z * v2.z);
            c_xy += k * (s.x * s.y + v0.x * v0.y + v1.x * v1.y + v2.x * v2.y);
            c_xz += k * (s.x * s.z + v0.x * v0.z + v1.x * v1.z + v2.x * v2.z);
            c_yz += k * (s.y * s.z + v0.y * v0.z + v1.y * v1.z + v2.y * v2.z);
        }
    }

    if total_vol <= 1e-9 || !total_vol.is_finite() {
        let b = build_box_physical_config(fallback_size);
        return (b.unscaled_volume, b.unscaled_cofm, b.unscaled_vol_inertia_diags, b.unscaled_vol_inertia_off_diags);
    }

    let c = weighted_c / total_vol;
    // Shift covariance to center of mass: C'_ij = C_ij - V * c_i * c_j
    let xx = (c_xx - total_vol * c.x * c.x).max(0.0);
    let yy = (c_yy - total_vol * c.y * c.y).max(0.0);
    let zz = (c_zz - total_vol * c.z * c.z).max(0.0);
    let xy = c_xy - total_vol * c.x * c.y;
    let xz = c_xz - total_vol * c.x * c.z;
    let yz = c_yz - total_vol * c.y * c.z;

    let diags = Vec3::new((yy + zz) as f32, (xx + zz) as f32, (xx + yy) as f32);
    let off_diags = Vec3::new((-xy) as f32, (-xz) as f32, (-yz) as f32);
    (total_vol as f32, c.as_vec3(), diags, off_diags)
}

/// Encodes `PhysicalConfigData` (`CSGPHS` v8) and `Unscaled*` mass/inertia
/// properties from already-decomposed unit-box convex hulls (`[-0.5, 0.5]`).
pub fn build_physical_config_from_hulls(
    unit_hulls: &[Vec<Vec3>],
    initial_size: Vec3,
    fidelity: u32,
) -> PhysicalConfig {
    let size = initial_size.max(Vec3::splat(0.05));
    if fidelity == FIDELITY_BOX || unit_hulls.is_empty() {
        return build_box_physical_config(size);
    }
    let scaled_hulls: Vec<Vec<Vec3>> = unit_hulls
        .iter()
        .map(|pts| pts.iter().map(|&u| u * size).collect())
        .collect();
    let canonical: Vec<CanonicalHull> = scaled_hulls.iter().filter_map(|pts| canonicalize_hull(pts)).collect();
    let Ok(data) = encode_hulls(fidelity, &scaled_hulls) else {
        return build_box_physical_config(size);
    };
    let (unscaled_volume, unscaled_cofm, unscaled_vol_inertia_diags, unscaled_vol_inertia_off_diags) =
        integrate_hulls_mass_props(&canonical, size);
    PhysicalConfig {
        data,
        unscaled_volume,
        unscaled_cofm,
        unscaled_vol_inertia_diags,
        unscaled_vol_inertia_off_diags,
    }
}

/// What a MeshPart or union with this mesh stores for a CollisionFidelity (and,
/// for Tunable, a `Tuning`), as Studio 0.751 does: the collision hulls in the
/// mesh's own coordinates, and at every fidelity the mass of the mesh itself.
/// `size`: the part's InitialSize.
///
/// Files and Team Create carry nothing else about the fidelity.
pub fn stored_config(mesh: &rustudio_core::mesh::MeshData, size: Vec3, fidelity: u32, tuning: Tuning) -> PhysicalConfig {
    let scale = size / (mesh.max - mesh.min).max(Vec3::splat(1e-5));
    let positions: Vec<Vec3> = mesh.positions.iter().map(|p| *p * scale).collect();
    let mut config = config_in_part_space(&positions, &[], size, fidelity, tuning);
    config.set_mass(integrate_closed_mesh_mass_props(&positions, &[]));
    config
}

/// `stored_config` from the mesh's hulls in its unit box, already made.
pub fn stored_config_from_hulls(mesh: &rustudio_core::mesh::MeshData, unit_hulls: &[Vec<Vec3>], size: Vec3, fidelity: u32) -> PhysicalConfig {
    let scale = size / (mesh.max - mesh.min).max(Vec3::splat(1e-5));
    let centre = (mesh.min + mesh.max) * 0.5 * scale;
    let hulls: Vec<Vec<Vec3>> = unit_hulls.iter().map(|h| h.iter().map(|p| *p * size + centre).collect()).collect();
    let mut config = build_box_physical_config(size);
    if let Ok(data) = encode_hulls(fidelity, &hulls) {
        config.data = data;
    }
    let positions: Vec<Vec3> = mesh.positions.iter().map(|p| *p * scale).collect();
    config.set_mass(integrate_closed_mesh_mass_props(&positions, &[]));
    config
}

/// Computes `PhysicalConfigData` (`CSGPHS` v8) and `Unscaled*` mass/inertia
/// properties for a mesh's triangle-list vertex positions at `initial_size` and
/// `fidelity` (`Enum.CollisionFidelity`).
pub fn build_physical_config(positions: &[Vec3], initial_size: Vec3, fidelity: u32) -> PhysicalConfig {
    let size = initial_size.max(Vec3::splat(0.05));
    if fidelity == FIDELITY_BOX {
        return build_box_physical_config(size);
    }
    if fidelity != FIDELITY_HULL {
        let finite = || positions.iter().filter(|p| p.is_finite());
        let (lo, hi) = finite().fold((Vec3::INFINITY, Vec3::NEG_INFINITY), |(lo, hi), p| (lo.min(*p), hi.max(*p)));
        let (centre, extent) = ((lo + hi) * 0.5, (hi - lo).max(Vec3::splat(1e-5)));
        let sized: Vec<Vec3> = positions.iter().map(|p| (*p - centre) / extent * size).collect();
        return config_in_part_space(&sized, &[], size, fidelity, Tuning::default());
    }
    let Some(hull) = crate::collision::hull_from_positions(positions) else {
        return build_box_physical_config(size);
    };
    build_physical_config_from_hulls(&[hull], size, fidelity)
}

/// Exact f64 tetrahedral volume, center of mass, and volume-inertia tensor for
/// a closed triangle mesh (either indexed via `indices` or flat triangle soup
/// when `indices` is empty). Returns `None` if the mesh is degenerate or has
/// non-positive signed volume.
pub fn integrate_closed_mesh_mass_props(
    positions: &[Vec3],
    indices: &[u32],
) -> Option<(f32, Vec3, Vec3, Vec3)> {
    let tri_count = if indices.is_empty() {
        positions.len() / 3
    } else {
        indices.len() / 3
    };
    if tri_count == 0 {
        return None;
    }
    let mut lo = Vec3::splat(f32::INFINITY);
    let mut hi = Vec3::splat(f32::NEG_INFINITY);
    for &p in positions {
        if p.is_finite() {
            lo = lo.min(p);
            hi = hi.max(p);
        }
    }
    if !lo.is_finite() || !hi.is_finite() {
        return None;
    }
    // Shift origin to bounds center before tetrahedral integration to avoid
    // catastrophic cancellation on off-center CSG meshes.
    let ref_p = ((lo + hi) * 0.5).as_dvec3();
    let mut total_vol = 0.0f64;
    let mut weighted_c = DVec3::ZERO;
    let mut c_xx = 0.0f64;
    let mut c_yy = 0.0f64;
    let mut c_zz = 0.0f64;
    let mut c_xy = 0.0f64;
    let mut c_xz = 0.0f64;
    let mut c_yz = 0.0f64;

    for t in 0..tri_count {
        let (v0, v1, v2) = if indices.is_empty() {
            (
                positions[t * 3].as_dvec3() - ref_p,
                positions[t * 3 + 1].as_dvec3() - ref_p,
                positions[t * 3 + 2].as_dvec3() - ref_p,
            )
        } else {
            let (i0, i1, i2) = (
                indices[t * 3] as usize,
                indices[t * 3 + 1] as usize,
                indices[t * 3 + 2] as usize,
            );
            if i0 >= positions.len() || i1 >= positions.len() || i2 >= positions.len() {
                continue;
            }
            (
                positions[i0].as_dvec3() - ref_p,
                positions[i1].as_dvec3() - ref_p,
                positions[i2].as_dvec3() - ref_p,
            )
        };
        let dv = v0.dot(v1.cross(v2)) / 6.0;
        if dv.abs() < 1e-18 || !dv.is_finite() {
            continue;
        }
        total_vol += dv;
        let s = v0 + v1 + v2;
        weighted_c += s * (dv * 0.25);
        let k = dv / 20.0;
        c_xx += k * (s.x * s.x + v0.x * v0.x + v1.x * v1.x + v2.x * v2.x);
        c_yy += k * (s.y * s.y + v0.y * v0.y + v1.y * v1.y + v2.y * v2.y);
        c_zz += k * (s.z * s.z + v0.z * v0.z + v1.z * v1.z + v2.z * v2.z);
        c_xy += k * (s.x * s.y + v0.x * v0.y + v1.x * v1.y + v2.x * v2.y);
        c_xz += k * (s.x * s.z + v0.x * v0.z + v1.x * v1.z + v2.x * v2.z);
        c_yz += k * (s.y * s.z + v0.y * v0.z + v1.y * v1.z + v2.y * v2.z);
    }

    if total_vol <= 1e-9 || !total_vol.is_finite() {
        return None;
    }
    let c_rel = weighted_c / total_vol;
    let xx = (c_xx - total_vol * c_rel.x * c_rel.x).max(0.0);
    let yy = (c_yy - total_vol * c_rel.y * c_rel.y).max(0.0);
    let zz = (c_zz - total_vol * c_rel.z * c_rel.z).max(0.0);
    let xy = c_xy - total_vol * c_rel.x * c_rel.y;
    let xz = c_xz - total_vol * c_rel.x * c_rel.z;
    let yz = c_yz - total_vol * c_rel.y * c_rel.z;

    let diags = Vec3::new((yy + zz) as f32, (xx + zz) as f32, (xx + yy) as f32);
    let off_diags = Vec3::new((-xy) as f32, (-xz) as f32, (-yz) as f32);
    if !diags.is_finite() || !off_diags.is_finite() || diags.min_element() <= 0.0 {
        return None;
    }
    let c_abs = (c_rel + ref_p).as_vec3();
    Some((total_vol as f32, c_abs, diags, off_diags))
}

/// Builds a `PhysicalConfig` for `CollisionFidelity.Box` from raw part-space
/// bounds `[lo, hi]` and `initial_size` (preserving off-center bounds centers).
pub fn build_box_physical_config_in_part_space(lo: Vec3, hi: Vec3, initial_size: Vec3) -> PhysicalConfig {
    let mut cfg = build_box_physical_config(initial_size);
    if lo.is_finite() && hi.is_finite() {
        let centre = (lo + hi) * 0.5;
        if centre.is_finite() && centre.length_squared() > 1e-10 {
            cfg.unscaled_cofm = centre;
        }
    }
    cfg
}

/// Computes `PhysicalConfigData` (`CSGPHS` v8) and `Unscaled*` mass/inertia
/// properties for an `EditableMesh` directly in raw local coordinates
/// (preserving off-center positions and loose-vertex bounds).
pub fn build_editable_physical_config(
    face_positions: &[Vec3],
    all_verts: &[Vec3],
    bounds_lo: Vec3,
    bounds_hi: Vec3,
    initial_size: Vec3,
    fidelity: u32,
) -> PhysicalConfig {
    if fidelity == FIDELITY_BOX || face_positions.len() < 3 {
        return build_box_physical_config_in_part_space(bounds_lo, bounds_hi, initial_size);
    }
    let has_loose_outside = {
        let mut flo = Vec3::splat(f32::INFINITY);
        let mut fhi = Vec3::splat(f32::NEG_INFINITY);
        for &p in face_positions {
            if p.is_finite() {
                flo = flo.min(p);
                fhi = fhi.max(p);
            }
        }
        flo.is_finite()
            && fhi.is_finite()
            && ((bounds_lo - flo).abs().max_element() > 1e-4 || (bounds_hi - fhi).abs().max_element() > 1e-4)
    };
    if fidelity == FIDELITY_HULL || has_loose_outside {
        if let Some(canon) = canonicalize_hull(all_verts) {
            let hulls = vec![canon.verts.clone()];
            if let Ok(data) = encode_hulls(fidelity, &hulls) {
                let (vol, cofm, diags, off_diags) =
                    integrate_hulls_mass_props(&[canon], initial_size.max(Vec3::splat(0.05)));
                return PhysicalConfig {
                    data,
                    unscaled_volume: vol,
                    unscaled_cofm: cofm,
                    unscaled_vol_inertia_diags: diags,
                    unscaled_vol_inertia_off_diags: off_diags,
                };
            }
        }
    }
    build_physical_config_in_part_space(face_positions, &[], initial_size, fidelity)
}

/// Computes `PhysicalConfigData` (`CSGPHS` v8) and `Unscaled*` mass/inertia
/// properties directly in part-local `InitialSize` space (preserving off-center
/// bounds centers for `GeometryService:*Async` parts and using exact closed-mesh
/// tetrahedral integration for concave `Default`/`Precise` CSG geometry).
pub fn build_physical_config_in_part_space(
    positions: &[Vec3],
    indices: &[u32],
    initial_size: Vec3,
    fidelity: u32,
) -> PhysicalConfig {
    config_in_part_space(positions, indices, initial_size, fidelity, Tuning::default())
}

/// The same for a union, which Default splits in its own way.
pub fn build_union_config(positions: &[Vec3], initial_size: Vec3, fidelity: u32) -> PhysicalConfig {
    config_in_part_space(positions, &[], initial_size, fidelity, Tuning { union: true, ..Tuning::default() })
}

fn config_in_part_space(
    positions: &[Vec3],
    indices: &[u32],
    initial_size: Vec3,
    fidelity: u32,
    tuning: Tuning,
) -> PhysicalConfig {
    let mut lo = Vec3::splat(f32::INFINITY);
    let mut hi = Vec3::splat(f32::NEG_INFINITY);
    for &p in positions {
        if p.is_finite() {
            lo = lo.min(p);
            hi = hi.max(p);
        }
    }
    let (ext, centre) = if lo.is_finite() && hi.is_finite() {
        ((hi - lo).max(Vec3::splat(1e-4)), (lo + hi) * 0.5)
    } else {
        (initial_size.max(Vec3::splat(0.05)), Vec3::ZERO)
    };
    let box_cfg = |c: Vec3| {
        let mut b = build_box_physical_config(initial_size.max(Vec3::splat(0.05)));
        b.unscaled_cofm = c;
        b
    };
    if positions.len() < 3 {
        return box_cfg(centre);
    }
    if fidelity == FIDELITY_BOX {
        return box_config(lo, hi, initial_size);
    }

    // The exact triangle list, for collision.rs.
    let flat_owned;
    let tri_pos: &[Vec3] = if indices.is_empty() {
        positions
    } else {
        flat_owned = indices
            .iter()
            .filter_map(|&i| positions.get(i as usize).copied())
            .collect::<Vec<_>>();
        &flat_owned
    };

    let kind = if tuning.union && fidelity == FIDELITY_DEFAULT { HALVED_TYPE } else { geometry_type(fidelity) };
    let (canonical, precision) = if matches!(fidelity, FIDELITY_DEFAULT | FIDELITY_PRECISE) {
        let Some(pieces) = crate::collision::sized_pieces(tri_pos, fidelity, tuning.union, tuning.stop) else {
            return box_cfg(centre);
        };
        (pieces.iter().map(|p| CanonicalHull::of(p, Vec3::ONE)).collect(), 0.0)
    } else if fidelity == FIDELITY_TUNABLE {
        let part = tuning.size.unwrap_or(initial_size);
        let stretch = part / initial_size;
        let stretch = if stretch.is_finite() && stretch.min_element() > 0.0 { stretch } else { Vec3::ONE };
        let sized = tri_pos.iter().map(|p| *p * stretch).collect();
        let Some((pieces, precision)) = crate::collision::tunable_pieces(sized, part.max_element(), tuning) else {
            return box_cfg(centre);
        };
        (pieces.iter().map(|p| CanonicalHull::of(p, stretch)).collect(), precision)
    } else {
        let Some(hull) = crate::collision::hull_from_positions(tri_pos) else {
            return box_cfg(centre);
        };
        let hull = canonicalize_hull(&hull.iter().map(|&u| u * ext + centre).collect::<Vec<_>>());
        (hull.into_iter().collect::<Vec<_>>(), 0.0)
    };
    let Ok(data) = encode_canonical(kind, precision, &canonical) else {
        return box_cfg(centre);
    };

    let of_the_mesh = (fidelity != FIDELITY_HULL).then(|| integrate_closed_mesh_mass_props(positions, indices)).flatten();
    let (unscaled_volume, unscaled_cofm, unscaled_vol_inertia_diags, unscaled_vol_inertia_off_diags) =
        of_the_mesh.unwrap_or_else(|| integrate_hulls_mass_props(&canonical, initial_size.max(Vec3::splat(0.05))));

    PhysicalConfig {
        data,
        unscaled_volume,
        unscaled_cofm,
        unscaled_vol_inertia_diags,
        unscaled_vol_inertia_off_diags,
    }
}

/// (runtime_ext's raycast test in the root crate builds this hull, so it is
/// not test-only code in this crate; its own tests use it too.)
#[cfg(any(test, feature = "test-support"))]
pub fn cube_blob() -> Vec<u8> {
    let verts: [[f32; 3]; 8] = [
        [-1.0, 1.0, -1.0],
        [1.0, 1.0, 1.0],
        [1.0, 1.0, -1.0],
        [-1.0, -1.0, -1.0],
        [1.0, -1.0, -1.0],
        [1.0, -1.0, 1.0],
        [-1.0, -1.0, 1.0],
        [-1.0, 1.0, 1.0],
    ];
    let mut raw = Vec::new();
    for v in [1u32, 8, 12, 8, 12, 0, 23, 4, 96] {
        raw.extend(v.to_le_bytes());
    }
    for v in [-1.0f32, -1.0, -1.0, 1.0, 1.0, 1.0] {
        raw.extend(v.to_bits().to_le_bytes());
    }
    // The CLERS word of Laser Tag's blob 26 (one partial word).
    raw.extend(0x0014_5bb7u32.to_le_bytes());
    for v in verts.iter().flatten() {
        raw.extend(v.to_bits().to_le_bytes());
    }
    let mut blob = b"CSGPHS".to_vec();
    blob.extend(8u32.to_le_bytes());
    blob.extend([2u8, 0]);
    blob.extend(zstd::stream::encode_all(&raw[..], 3).unwrap());
    blob
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn resetting_the_registry_keeps_live_queries_on_their_own_geometry() {
        let mut reg = Registry::default();
        let Geometry::Pieces(old) = reg.read(b"cube", &cube_blob(), "cube") else { panic!("block") };
        let weak = Arc::downgrade(&old);
        reg = Registry::default();
        let tetra = encode_hulls(FIDELITY_HULL, &[vec![Vec3::ZERO, Vec3::X, Vec3::Y, Vec3::Z]]).unwrap();
        let Geometry::Pieces(new) = reg.read(b"tetra", &tetra, "tetra") else { panic!("block") };
        let point = Vector::splat(-0.5);
        assert!(!collider_shape(&new, Vec3::ONE, false, true).unwrap().contains_local_point(point));
        assert!(collider_shape(&old, Vec3::ONE, false, true).unwrap().contains_local_point(point));
        drop(old);
        assert!(weak.upgrade().is_none());
    }

    #[test]
    fn decodes_a_one_hull_blob() {
        let Geometry::Pieces(p) = decode(&cube_blob()).unwrap() else { panic!("block") };
        assert_eq!(p.fidelity, FIDELITY_DEFAULT);
        assert_eq!(p.hulls.len(), 1);
        assert_eq!(p.hulls[0].points.len(), 8);
        assert_eq!(p.hulls[0].planes.len(), 6);
        assert_eq!(p.hulls[0].lo, Vec3::splat(-1.0));
    }

    #[test]
    fn stored_touch_hull_keeps_the_extremes_of_the_stretched_mesh() {
        let mut points = Vec::new();
        for i in 0..64 {
            let (y, x) = (std::f32::consts::TAU * i as f32 / 64.0).sin_cos();
            points.extend([Vec3::new(x, y, -1.0), Vec3::new(x, y, 1.0)]);
        }
        let expected = points.iter().map(|p| 4.0 * p.x + p.y).fold(f32::MIN, f32::max);
        let blob = encode_hulls(FIDELITY_HULL, &[points]).unwrap();
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let part = doc.dom.insert(ws, rbx_dom_weak::InstanceBuilder::new("MeshPart")
            .with_property("PhysicalConfigData", SharedString::new(blob)));
        let Geometry::Pieces(p) = of_part(&doc, part).unwrap() else { panic!("block") };
        let _unit = collider_shape(&p, Vec3::ONE, true, true).unwrap();
        let shape = collider_shape(&p, Vec3::new(4.0, 1.0, 1.0), true, true).unwrap();
        let pts = shape.as_convex_polyhedron().unwrap().points();
        assert!(pts.len() <= 50);
        let extent = pts.iter().map(|p| p.x + p.y).fold(f32::MIN, f32::max);
        assert!((extent - expected).abs() < 1e-5);
    }

    #[test]
    fn stretched_stored_hulls_keep_slopes_and_only_bridge_gaps_for_touch() {
        use rapier3d::parry::{math::Pose, query::intersection_test, shape::Cuboid};
        let left = vec![Vec3::ZERO, Vec3::X, Vec3::Y, Vec3::Z];
        let right = left.iter().map(|p| *p + Vec3::X * 3.0).collect();
        let blob = encode_hulls(FIDELITY_PRECISE, &[left, right]).unwrap();
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let part = doc.dom.insert(ws, rbx_dom_weak::InstanceBuilder::new("MeshPart")
            .with_property("PhysicalConfigData", SharedString::new(blob)));
        let Geometry::Pieces(p) = of_part(&doc, part).unwrap() else { panic!("block") };
        let mut template = None;
        for size in [Vec3::ONE, Vec3::new(4.0, 2.0, 1.0), Vec3::new(0.5, 3.0, 2.0)] {
            let shape = collider_shape(&p, size, false, true).unwrap();
            let lazy = shape.as_shape::<ScaledCompound>().unwrap();
            if let Some(first) = &template {
                assert!(Arc::ptr_eq(first, &lazy.source));
            } else {
                assert!(lazy.source.unit.get().is_none());
            }
            template = Some(lazy.source.clone());
            let bounds = shape.compute_aabb(&Pose::IDENTITY);
            assert_eq!(bounds.maxs, Vector::new(4.0 * size.x, size.y, size.z));
            // Rays leave the stretched pieces unmade, and meet the same as they do.
            let stretched = lazy.source.unit().scale_dyn(lazy.scale, 0).unwrap();
            let rays = [
                (Vector::new(0.25, 1.0, 0.25), -Vector::Y),
                (Vector::new(3.2, 0.2, -2.0), Vector::new(0.1, 0.0, 2.0)),
                (Vector::new(3.2, 0.2, 0.2), Vector::X),
                (Vector::new(-1.0, 0.1, 0.1), Vector::new(3.0, 0.1, 0.2)),
                (Vector::new(2.0, 0.1, 0.1), Vector::Y),
            ];
            for (origin, dir) in rays {
                let ray = Ray::new(origin * lazy.scale, dir * lazy.scale);
                for solid in [true, false] {
                    let hits = [&*shape as &dyn Shape, &*stretched].map(|s| s.cast_local_ray_and_get_normal(&ray, 10.0, solid));
                    match hits {
                        [Some(a), Some(b)] => {
                            assert!((a.time_of_impact - b.time_of_impact).abs() < 1e-5, "{a:?} {b:?}");
                            assert!(a.normal.dot(b.normal) > 0.99999, "{a:?} {b:?}");
                        }
                        [a, b] => assert!(a.is_none() && b.is_none(), "{a:?} {b:?}"),
                    }
                }
            }
            assert!(lazy.scaled.get().is_none());
            let probe = Cuboid::new(Vector::splat(0.01));
            let inside = Pose::from_parts(Vector::new(size.x * 3.1, size.y * 0.1, size.z * 0.1), Default::default());
            assert!(intersection_test(&Pose::IDENTITY, &*shape, &inside, &probe).unwrap().intersecting);
            assert_eq!(bounds, lazy.resolve().compute_local_aabb());
            let ray = Ray::new(Vector::new(size.x * 0.25, size.y, size.z * 0.25), -Vector::Y);
            let hit = shape.cast_local_ray_and_get_normal(&ray, 10.0, true).unwrap();
            assert!((hit.time_of_impact - size.y * 0.5).abs() < 1e-5);
            assert!(hit.normal.dot(Vector::new(1.0 / size.x, 1.0 / size.y, 1.0 / size.z).normalize()) > 0.9999);
            let gap = Vector::new(size.x * 2.0, size.y * 0.1, size.z * 0.1);
            assert!(!shape.contains_local_point(gap));
            assert!(collider_shape(&p, size, true, true).unwrap().contains_local_point(gap));
        }
    }

    /// Rays at the slope of a stretched wedge: exactly, nearly and not at all
    /// head-on to it before the stretch, from outside, on it and inside.
    #[test]
    fn rays_get_the_normal_of_a_stretched_slope() {
        // (A shape of its own: the test above looks at what is kept of its.)
        let left = vec![Vec3::ZERO, Vec3::X, Vec3::Y, Vec3::Z];
        let right = left.iter().map(|p| *p + Vec3::X * 5.0).collect();
        let blob = encode_hulls(FIDELITY_PRECISE, &[left, right]).unwrap();
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let part = doc.dom.insert(ws, rbx_dom_weak::InstanceBuilder::new("MeshPart")
            .with_property("PhysicalConfigData", SharedString::new(blob)));
        let Geometry::Pieces(p) = of_part(&doc, part).unwrap() else { panic!("block") };
        let on_slope = Vector::new(0.25, 0.25, 0.5);
        for size in [Vec3::new(4.0, 2.0, 1.0), Vec3::new(0.5, 3.0, 2.0), Vec3::new(1.0, 1.0, 16.0), Vec3::ONE] {
            let shape = collider_shape(&p, size, false, true).unwrap();
            let scale = shape.as_shape::<ScaledCompound>().unwrap().scale;
            let slope = (Vector::ONE / scale).normalize();
            for off in [0.0, 1e-7, 1e-5, 3e-4, 9e-4, 2e-3, 0.1, 0.6] {
                let dir = Vector::new(-1.0 + off, -1.0 - off, -1.0);
                let cast = |from: Vector, solid: bool| {
                    let ray = Ray::new(from * scale, dir * scale);
                    let hit = shape.cast_local_ray_and_get_normal(&ray, 10.0, solid).unwrap();
                    (hit.time_of_impact, hit.normal)
                };
                let same = |a: Vector, b: Vector| a.dot(b) > 0.99999;
                for solid in [true, false] {
                    let (time, normal) = cast(on_slope - dir * 2.0, solid);
                    assert!((time - 2.0).abs() < 1e-5 && same(normal, slope), "outside {size} {off} {solid}: {time} {normal}");
                    let (time, normal) = cast(on_slope, solid);
                    assert!(time.abs() < 1e-5 && same(normal, slope), "on it {size} {off} {solid}: {time} {normal}");
                }
                let inside = on_slope + dir * 0.125;
                let (time, normal) = cast(inside, true);
                assert!(time == 0.0 && same(normal, -(dir * scale).normalize()), "inside {size} {off}: {time} {normal}");
                // (not solid: the face it leaves by, turned against the ray)
                let (time, normal) = cast(inside, false);
                assert!(time > 0.01 && normal.abs().max_element() == 1.0 && normal.dot(dir * scale) < 0.0, "leaving {size} {off}: {time} {normal}");
            }
        }
    }

    #[test]
    fn decodes_thin_piece_when_parry_cannot_finish_the_hull() {
        // This near-collinear point order triggers Parry's "exiting an unfinished work".
        let points: [[f32; 3]; 14] = [
            [89.0, 82.76311, -86.3303],
            [96.0, 89.2745, -93.1268],
            [-20.0, -18.5918, 19.393002],
            [67.0, 62.3069, -64.994804],
            [82.0, 76.2571, -79.5425],
            [-83.0, -77.186104, 80.5007],
            [77.0, 71.6131, -74.681305],
            [54.0, 50.2123, -52.371902],
            [-30.0, -27.8922, 29.090101],
            [-8.0, -7.4456, 7.7510004],
            [-47.0, -43.7135, 45.5878],
            [-13.0, -12.0893, 12.6183],
            [-92.0, -85.5532, 89.2365],
            [47.0, 43.7196, -45.5829],
        ];
        let mixed = Arc::new(vec![
            points.map(Vec3::from_array).to_vec(),
            vec![Vec3::ZERO, Vec3::X, Vec3::Y, Vec3::Z],
        ]);
        let solid = crate::collision::shape_from_hulls(&mixed, Vec3::ONE).unwrap();
        assert_eq!(solid.compute_local_aabb().extents(), rapier3d::prelude::Vector::ONE);
        let mut raw = Vec::new();
        for v in [1u32, 14, 24, 14, 24, 0, 14, 4, 168] {
            raw.extend(v.to_le_bytes());
        }
        let lo = Vec3::new(-92.0, -85.5532, -93.1268);
        let hi = Vec3::new(96.0, 89.2745, 89.2365);
        for v in [lo.to_array(), hi.to_array()].into_iter().flatten() {
            raw.extend(v.to_le_bytes());
        }
        raw.extend(7u32.to_le_bytes()); // 11 C symbols followed by E.
        for v in points.into_iter().flatten() {
            raw.extend(v.to_le_bytes());
        }
        let mut blob = b"CSGPHS\x08\0\0\0\x03\0".to_vec();
        blob.extend(zstd::stream::encode_all(&raw[..], 3).unwrap());
        let Geometry::Pieces(p) = decode(&blob).unwrap() else { panic!("block") };
        assert_eq!(p.bounds(), Some((lo, hi)));
    }

    /// Studio's PreciseConvexDecomposition encodes single-triangle terrain sheets
    /// as 3-vertex Edgebreaker hulls (CLERS symbol `E` = 0b111, 0 C's -> 3 verts,
    /// 2 double-sided faces). `decode` must keep them in `tris` so rays and
    /// overlaps hit them instead of dropping half of a terrain mesh.
    #[test]
    fn decodes_three_vertex_triangle_hulls_into_tris() {
        let tri = [
            Vec3::new(-1.0, 0.0, -1.0),
            Vec3::new(1.0, 0.0, -1.0),
            Vec3::new(0.0, 0.0, 1.0),
        ];
        // Header: 1 hull, 3 verts, 2 tris, max_v=3, max_t=2, extra=0, nbits=3, clers=4, verts=36
        let mut raw = Vec::new();
        for v in [1u32, 3, 2, 3, 2, 0, 3, 4, 36] {
            raw.extend(v.to_le_bytes());
        }
        for v in [-1.0f32, 0.0, -1.0, 1.0, 0.0, 1.0] {
            raw.extend(v.to_bits().to_le_bytes());
        }
        // Single CLERS symbol `E` (111), right-aligned in the partial word -> 0b111 = 7.
        raw.extend(7u32.to_le_bytes());
        for p in tri {
            for c in p.to_array() {
                raw.extend(c.to_bits().to_le_bytes());
            }
        }
        let mut blob = b"CSGPHS".to_vec();
        blob.extend(8u32.to_le_bytes());
        blob.extend([3u8, 0]);
        blob.extend(zstd::stream::encode_all(&raw[..], 3).unwrap());

        let Geometry::Pieces(p) = decode(&blob).expect("decode 3-vertex hull") else {
            panic!("expected Pieces");
        };
        assert_eq!(p.fidelity, FIDELITY_PRECISE);
        assert_eq!(p.tris.len(), 1);
        let xf = rustudio_core::math::Xform { pos: Vec3::ZERO, rot: glam::Mat3::IDENTITY };
        let hit = ray(&p, &xf, Vec3::ONE, Vec3::new(0.0, 5.0, 0.0), Vec3::NEG_Y, 10.0);
        let (dist, n) = hit.expect("ray must hit 3-vertex hull triangle");
        assert!((dist - 5.0).abs() < 1e-4, "dist={dist}");
        assert!(n.y > 0.99, "normal={n:?}");
    }

    /// Nothing is between two sheets, one above the other, at
    /// PreciseConvexDecomposition.
    #[test]
    fn precise_open_multilayer_terrain_keeps_air_gap_clear() {
        let mut positions = Vec::new();
        // Lower open sheet at y = -20, upper open overhang at y = +20 (40-stud gap).
        for y in [-20.0f32, 20.0] {
            let a = Vec3::new(-20.0, y, -20.0);
            let b = Vec3::new(20.0, y, -20.0);
            let c = Vec3::new(20.0, y, 20.0);
            let d = Vec3::new(-20.0, y, 20.0);
            positions.extend_from_slice(&[a, b, c, a, c, d]);
        }
        // Small side fin to make the combined mesh non-convex.
        positions.extend_from_slice(&[
            Vec3::new(-20.0, -20.0, -20.0),
            Vec3::new(-20.0, 20.0, -20.0),
            Vec3::new(-20.0, 0.0, -15.0),
        ]);
        let size = Vec3::new(40.0, 40.0, 40.0);
        let cfg = build_physical_config(&positions, size, FIDELITY_PRECISE);
        let Geometry::Pieces(p) = decode(&cfg.data).expect("decode precise triangle sheet") else {
            panic!("expected Pieces");
        };
        assert_eq!(p.fidelity, FIDELITY_PRECISE);
        assert!(p.hulls.is_empty(), "all of it is flat");

        let xf = rustudio_core::math::Xform { pos: Vec3::ZERO, rot: glam::Mat3::IDENTITY };
        let hulls = overlap_hull_shapes(&p, Vec3::ONE).unwrap();
        // Box probe inside the open air gap (y = 0, height 6) must NOT hit!
        let gap_probe = rustudio_core::math::Xform { pos: Vec3::ZERO, rot: glam::Mat3::IDENTITY };
        assert!(!crate::query_shapes::part_pieces_tol(
            &gap_probe,
            Vec3::new(2.0, 6.0, 2.0),
            crate::query_shapes::BOX,
            &xf,
            Vec3::ONE,
            &p,
            &hulls,
            0.0,
        ));
        // Box probe intersecting the lower floor (y = -20) must hit!
        let floor_probe = rustudio_core::math::Xform { pos: Vec3::new(0.0, -20.0, 0.0), rot: glam::Mat3::IDENTITY };
        assert!(crate::query_shapes::part_pieces_tol(
            &floor_probe,
            Vec3::new(2.0, 2.0, 2.0),
            crate::query_shapes::BOX,
            &xf,
            Vec3::ONE,
            &p,
            &hulls,
            0.0,
        ));
        // Raycast from inside the gap downward hits the lower floor at y = -20.
        let (dist, _) = ray(&p, &xf, Vec3::ONE, Vec3::new(0.0, 0.0, 0.0), Vec3::NEG_Y, 30.0)
            .expect("ray down from gap hits lower floor");
        assert!((dist - 20.0).abs() < 1e-3, "dist={dist}");
    }

    /// The first piece of an L at PreciseConvexDecomposition, with its corners in
    /// the order Studio 0.751 stores them in.
    #[test]
    fn a_precise_piece_is_stored_as_studio_does() {
        let outline = [(0.0, 0.0), (4.0, 0.0), (4.0, 1.0), (1.0, 1.0), (1.0, 5.0), (0.0, 5.0)];
        let at = |i: usize, z: f32| Vec3::new(outline[i].0, outline[i].1, z);
        let mut positions = Vec::new();
        for [a, b, c] in [[0, 1, 2], [0, 2, 3], [5, 0, 3], [5, 3, 4]] {
            positions.extend([at(a, 2.0), at(b, 2.0), at(c, 2.0), at(a, 0.0), at(c, 0.0), at(b, 0.0)]);
        }
        for (i, j) in (0..6).map(|i| (i, (i + 1) % 6)) {
            positions.extend([at(i, 0.0), at(j, 0.0), at(j, 2.0), at(i, 0.0), at(j, 2.0), at(i, 2.0)]);
        }
        let config = build_physical_config_in_part_space(&positions, &[], Vec3::new(4.0, 5.0, 2.0), FIDELITY_PRECISE);
        let stored = crate::csgphs::read(&config.data).unwrap().unwrap();
        assert_eq!((stored.fidelity, stored.hulls.len()), (FIDELITY_PRECISE, 2));
        #[rustfmt::skip]
        let recorded = [
            [4.0, 1.0, 0.0], [1.0, 1.0, 2.0], [4.0, 1.0, 2.0], [4.0, 0.0, 0.0],
            [4.0, 0.0, 2.0], [0.0, 0.0, 2.0], [0.0, 0.0, 0.0], [1.0, 1.0, 0.0],
        ];
        assert_eq!(stored.hulls[0].points, recorded.map(Vec3::from_array));
    }

    #[test]
    fn block_blob_is_box_fidelity() {
        let g = decode(b"CSGPHS\0\0\0\0BLOCK").unwrap();
        assert_eq!(g.fidelity(), FIDELITY_BOX);
    }

    fn cube_positions(size: Vec3) -> Vec<Vec3> {
        let h = size * 0.5;
        let c = [
            Vec3::new(-h.x, -h.y, -h.z),
            Vec3::new(h.x, -h.y, -h.z),
            Vec3::new(h.x, h.y, -h.z),
            Vec3::new(-h.x, h.y, -h.z),
            Vec3::new(-h.x, -h.y, h.z),
            Vec3::new(h.x, -h.y, h.z),
            Vec3::new(h.x, h.y, h.z),
            Vec3::new(-h.x, h.y, h.z),
        ];
        let tris = [
            [0, 2, 1], [0, 3, 2],
            [4, 5, 6], [4, 6, 7],
            [0, 1, 5], [0, 5, 4],
            [2, 3, 7], [2, 7, 6],
            [0, 4, 7], [0, 7, 3],
            [1, 2, 6], [1, 6, 5],
        ];
        tris.into_iter().flat_map(|t| t.map(|i| c[i])).collect()
    }

    #[test]
    fn encode_decode_roundtrip_all_fidelities_and_mass_props() {
        let size = Vec3::new(2.0, 4.0, 6.0);
        let cube = cube_positions(size);
        let expected_vol = 2.0 * 4.0 * 6.0;
        let expected_diag = Vec3::new(
            (4.0 * 4.0 + 6.0 * 6.0) * expected_vol / 12.0,
            (2.0 * 2.0 + 6.0 * 6.0) * expected_vol / 12.0,
            (2.0 * 2.0 + 4.0 * 4.0) * expected_vol / 12.0,
        );

        for fidelity in [FIDELITY_BOX, FIDELITY_HULL, FIDELITY_DEFAULT, FIDELITY_PRECISE] {
            let cfg = build_physical_config(&cube, size, fidelity);
            let decoded = decode(&cfg.data).expect("CSGPHS v8 round-trip decode");
            assert_eq!(decoded.fidelity(), fidelity);
            assert!((cfg.unscaled_volume - expected_vol).abs() < 1e-3, "fid={fidelity} vol={}", cfg.unscaled_volume);
            assert!(cfg.unscaled_cofm.length() < 1e-4, "fid={fidelity} cofm={:?}", cfg.unscaled_cofm);
            assert!(
                (cfg.unscaled_vol_inertia_diags - expected_diag).length() < 1e-2,
                "fid={fidelity} diags={:?} expected={expected_diag:?}",
                cfg.unscaled_vol_inertia_diags
            );
            assert!(
                cfg.unscaled_vol_inertia_off_diags.length() < 1e-3,
                "fid={fidelity} off={:?}",
                cfg.unscaled_vol_inertia_off_diags
            );
            if fidelity != FIDELITY_BOX {
                let Geometry::Pieces(pieces) = decoded else { panic!("expected Pieces for fid={fidelity}") };
                assert_eq!(pieces.hulls.len(), 1);
                assert_eq!(pieces.hulls[0].points.len(), 8);
                assert!((pieces.hulls[0].lo - (-size * 0.5)).length() < 1e-4);
                assert!((pieces.hulls[0].hi - (size * 0.5)).length() < 1e-4);
            }
        }
    }

    #[test]
    fn encode_decode_concave_l_prism_splits_hulls_for_default_and_precise() {
        let obj = crate::collision::l_prism_obj();
        let mesh = rustudio_core::mesh::parse(obj.as_bytes()).expect("parse L prism");
        let positions = &mesh.positions;
        let size = (mesh.max - mesh.min).max(Vec3::splat(0.05));

        let hull_cfg = build_physical_config(positions, size, FIDELITY_HULL);
        let Geometry::Pieces(hull_p) = decode(&hull_cfg.data).unwrap() else { panic!("pieces") };
        assert_eq!(hull_p.fidelity, FIDELITY_HULL);
        assert_eq!(hull_p.hulls.len(), 1);

        let def_cfg = build_physical_config(positions, size, FIDELITY_DEFAULT);
        let Geometry::Pieces(def_p) = decode(&def_cfg.data).unwrap() else { panic!("pieces") };
        assert_eq!(def_p.fidelity, FIDELITY_DEFAULT);
        assert!(def_p.hulls.len() >= 2, "concave L prism should decompose into >= 2 hulls, got {}", def_p.hulls.len());
    }

    /// As observed in Studio 0.751: an off-centre mesh's hulls stay where the
    /// mesh has them, and the mass is the mesh's at every fidelity.
    #[test]
    fn stored_config_keeps_the_meshs_place_and_mass() {
        let mut mesh = rustudio_core::mesh::parse(crate::collision::l_prism_obj().as_bytes()).unwrap();
        let shift = Vec3::new(3.0, -1.0, 0.5);
        for p in mesh.positions.iter_mut().chain([&mut mesh.min, &mut mesh.max]) {
            *p += shift;
        }
        let size = (mesh.max - mesh.min) * 2.0;
        let mass = |c: &PhysicalConfig| (c.unscaled_volume, c.unscaled_cofm, c.unscaled_vol_inertia_diags);
        let first = stored_config(&mesh, size, FIDELITY_DEFAULT, Tuning::default());
        for fidelity in [FIDELITY_BOX, FIDELITY_HULL, FIDELITY_PRECISE, FIDELITY_TUNABLE] {
            let config = stored_config(&mesh, size, fidelity, Tuning::default());
            assert_eq!(mass(&config), mass(&first), "fidelity {fidelity}");
            // (Box: a box around the mesh, not the part's.)
            let read = if fidelity == FIDELITY_BOX { FIDELITY_HULL } else { fidelity };
            assert_eq!(config.fidelity(), read);
            let Geometry::Pieces(pieces) = decode(&config.data).unwrap() else { panic!("a box at {fidelity}") };
            let (lo, hi) = pieces.bounds().unwrap();
            assert!((lo - mesh.min * 2.0).abs().max_element() < 1e-3 && (hi - mesh.max * 2.0).abs().max_element() < 1e-3, "{fidelity}: {lo} {hi}");
        }
    }

    /// Default of a union has data of its own kind, which reads as Default too.
    #[test]
    fn a_unions_default_is_stored_as_studio_does() {
        let mesh = rustudio_core::mesh::parse(crate::collision::l_prism_obj().as_bytes()).unwrap();
        for (union, kind) in [(false, 2), (true, 6)] {
            let config = stored_config(&mesh, mesh.max - mesh.min, FIDELITY_DEFAULT, Tuning { union, ..Default::default() });
            assert_eq!((config.data[10], rustudio_core::collision_data::read(&config.data)), (kind, Some((FIDELITY_DEFAULT, 0.0))));
        }
    }

    /// A piece without thickness is stored with its triangles, as in Studio 0.751.
    #[test]
    fn flat_pieces_are_stored_with_both_sides() {
        // A box with a fin of one sheet on it.
        let slab = cube_positions(Vec3::new(4.0, 1.0, 4.0)).into_iter().map(|p| p + Vec3::Y * 0.5);
        let [a, b, c, d] = [(1.0, -2.0), (1.0, 2.0), (3.0, 2.0), (3.0, -2.0)].map(|(y, z)| Vec3::new(0.0, y, z));
        let positions: Vec<Vec3> = slab.chain([a, b, c, a, c, d]).collect();
        let config = build_physical_config_in_part_space(&positions, &[], Vec3::new(4.0, 3.0, 4.0), FIDELITY_DEFAULT);
        let data = crate::csgphs::read(&config.data).unwrap().unwrap();
        let (flat, solid): (Vec<_>, Vec<_>) = data.hulls.iter().partition(|h| !h.faces.is_empty());
        assert_eq!(solid.len(), 5);
        for (piece, z) in flat.iter().zip([0.0, -2.0]) {
            assert_eq!(piece.points, [(1.5, z), (3.0, z), (1.5, z + 2.0), (3.0, z + 2.0)].map(|(y, z)| Vec3::new(0.0, y, z)));
            assert_eq!(piece.faces, [[0, 1, 3], [0, 3, 2], [0, 2, 3], [0, 3, 1]]);
        }
        assert_eq!(flat.len(), 2);
        let Ok(Geometry::Pieces(pieces)) = decode(&config.data) else { panic!("no pieces") };
        assert_eq!((pieces.hulls.len(), pieces.tris.len()), (5, 8));
        assert!(pieces.bounds().unwrap().1.abs_diff_eq(Vec3::new(2.0, 3.0, 2.0), 1e-4));

        // Nothing but a sheet.
        let sheet = build_physical_config_in_part_space(&[a, b, c, a, c, d], &[], Vec3::new(0.05, 2.0, 4.0), FIDELITY_DEFAULT);
        let Ok(Geometry::Pieces(pieces)) = decode(&sheet.data) else { panic!("no pieces") };
        assert_eq!((pieces.hulls.len(), pieces.tris.len()), (0, 4));
    }

    /// Tunable goes by the part's Size, and its data stays at InitialSize.
    #[test]
    fn a_tunable_part_is_split_at_its_size() {
        let mesh = rustudio_core::mesh::parse(crate::collision::l_prism_obj().as_bytes()).unwrap();
        let size = mesh.max - mesh.min;
        let read = |part: Vec3, precision: Option<f32>| {
            let config = stored_config(&mesh, size, FIDELITY_TUNABLE, Tuning { size: Some(part), precision, ..Default::default() });
            let Ok(Geometry::Pieces(p)) = decode(&config.data) else { panic!("no pieces") };
            let (lo, hi) = p.bounds().unwrap();
            assert!((hi - lo - size).abs().max_element() < 1e-4, "{lo} {hi}");
            (p.hulls.len(), rustudio_core::collision_data::read(&config.data).unwrap())
        };
        let tiny = size * (0.5 / size.max_element());
        assert_eq!(read(tiny, None), (1, (FIDELITY_TUNABLE, 0.0)));
        assert_eq!(read(tiny, Some(1.0)), (2, (FIDELITY_TUNABLE, 1.0)));
        assert_eq!(read(size * 100.0, None), (2, (FIDELITY_TUNABLE, 1.0)));
        assert_eq!(read(size * 100.0, Some(0.0)), (1, (FIDELITY_TUNABLE, 0.0)));
    }

    /// The limit up to which Studio 0.751 takes a mesh for centred.
    #[test]
    fn a_box_is_the_parts_own_up_to_a_small_offset() {
        let half = Vec3::new(1.0, 2.0, 3.0);
        for (offset, fidelity) in [(0.0, FIDELITY_BOX), (0.0031, FIDELITY_BOX), (0.0033, FIDELITY_HULL), (5.0, FIDELITY_HULL)] {
            for axis in [Vec3::X, Vec3::NEG_Y, Vec3::Z] {
                let centre = axis * offset;
                let config = box_config(centre - half, centre + half, half * 2.0);
                assert_eq!(config.fidelity(), fidelity, "{centre}");
                if let Geometry::Pieces(pieces) = decode(&config.data).unwrap() {
                    let (lo, hi) = pieces.bounds().unwrap();
                    assert!(lo.abs_diff_eq(centre - half, 1e-5) && hi.abs_diff_eq(centre + half, 1e-5), "{lo} {hi}");
                    assert_eq!((pieces.hulls.len(), pieces.hulls[0].points.len()), (1, 8));
                }
            }
        }
    }

    #[test]
    fn build_physical_config_in_part_space_off_center_and_hollow() {
        // 1. Off-center 2x2x2 cube shifted by (+5, -3, +2) in part-local space.
        let shift = Vec3::new(5.0, -3.0, 2.0);
        let shifted: Vec<Vec3> = cube_positions(Vec3::splat(2.0)).into_iter().map(|p| p + shift).collect();
        let cfg = build_physical_config_in_part_space(&shifted, &[], Vec3::splat(2.0), FIDELITY_DEFAULT);
        assert!((cfg.unscaled_volume - 8.0).abs() < 1e-3, "vol={}", cfg.unscaled_volume);
        assert!((cfg.unscaled_cofm - shift).length() < 1e-3, "cofm={:?} want={shift:?}", cfg.unscaled_cofm);
        let Geometry::Pieces(pieces) = decode(&cfg.data).expect("decode off-center") else {
            panic!("expected Pieces");
        };
        assert_eq!(pieces.hulls.len(), 1);
        assert!((pieces.hulls[0].lo - (shift - Vec3::ONE)).length() < 1e-3);
        assert!((pieces.hulls[0].hi - (shift + Vec3::ONE)).length() < 1e-3);

        // 2. Hollow cube: 4x4x4 outer (vol 64) minus inverted 2x2x2 inner cavity (vol 8) => exact vol 56.
        let mut hollow = cube_positions(Vec3::splat(4.0));
        let inner = cube_positions(Vec3::splat(2.0));
        for tri in inner.chunks_exact(3) {
            // Flip winding for interior cavity.
            hollow.extend_from_slice(&[tri[0], tri[2], tri[1]]);
        }
        let h_def = build_physical_config_in_part_space(&hollow, &[], Vec3::splat(4.0), FIDELITY_DEFAULT);
        assert!(
            (h_def.unscaled_volume - 56.0).abs() < 0.25,
            "hollow Default volume should match exact closed mesh (56), got {}",
            h_def.unscaled_volume
        );
        let h_hull = build_physical_config_in_part_space(&hollow, &[], Vec3::splat(4.0), FIDELITY_HULL);
        assert!(
            (h_hull.unscaled_volume - 64.0).abs() < 0.25,
            "Hull fidelity volume should match outer convex hull (64), got {}",
            h_hull.unscaled_volume
        );
    }

    #[test]
    fn ray_preserves_normal_on_heavily_downscaled_cm_stair_ramp() {
        // Reproduces centimetre-imported FBX stair ramps (e.g. GiantMap H2110 /
        // H2019: InitialSize ~254x348x523, Size ~8.4x11.52x17.32, scale ~0.033)
        // hit by vertical NavGrid floor rays starting ~150 studs above.
        // Previously f32 cancellation in `lo + ld * enter` failed the fixed 1e-4
        // plane residual check on ~42%+ of columns, returning `Vec3::ZERO`.
        let pts = vec![
            Vec3::new(126.79246, -173.88678, -232.41417),
            Vec3::new(-126.79247, -173.88678, -261.43396),
            Vec3::new(126.79246, -173.88678, -261.43396),
            Vec3::new(126.79246, 154.5509, 261.43396),
            Vec3::new(126.79246, 173.88678, 261.43396),
            Vec3::new(-126.79247, 173.88678, 261.43396),
            Vec3::new(-126.79247, 154.5509, 261.43396),
            Vec3::new(-126.79247, -173.88678, -232.41417),
        ];
        let hull = hull_of(pts).expect("stair ramp hull");
        let hull_bvh = PieceBvh::build(&[(hull.lo, hull.hi)]);
        let pieces = Pieces {
            id: 0,
            fidelity: FIDELITY_DEFAULT,
            mass: None,
            hulls: vec![hull],
            tris: Vec::new(),
            hull_bvh,
            tri_bvh: PieceBvh::default(),
        };
        let initial = Vec3::new(253.58493, 347.77356, 522.8679);
        let size = Vec3::new(8.4, 11.52, 17.32);
        let s = scale(initial, size);
        let xf = rustudio_core::math::Xform {
            pos: Vec3::new(-13.64, -6.0, 33.26),
            rot: glam::Mat3::IDENTITY,
        };
        for top_y in [40.0f32, 80.0, 120.0, 160.0] {
            for iz in -8..=8 {
                let z = xf.pos.z + iz as f32;
                let o = Vec3::new(xf.pos.x, top_y, z);
                let (dist, normal) = ray(&pieces, &xf, s, o, Vec3::NEG_Y, 250.0)
                    .unwrap_or_else(|| panic!("ray missed ramp at top_y={top_y} iz={iz}"));
                assert!(dist > 0.0 && dist < 250.0);
                assert!(
                    normal.y > 0.8 && (normal.length() - 1.0).abs() < 1e-4,
                    "bad ramp normal at top_y={top_y} iz={iz}: {normal:?}"
                );
            }
        }
    }
}
