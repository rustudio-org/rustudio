//! Derived from ConvexDecomposition by John W. Ratcliff, as it comes with Bullet
//! 2.82 (ConvexDecomposition.cpp, concavity.cpp, splitplane.cpp, planetri.cpp,
//! vlookup.cpp, meshvolume.cpp, cd_vector.h), Copyright (c) 2004 Open Dynamics
//! Framework Group, www.physicstools.org, BSD-3-Clause: see
//! LICENSE-CONVEXDECOMPOSITION. Rewritten in Rust.
//!
//! CollisionFidelity.Default for MeshParts: the surface is cut across the middle
//! of its box until little is missing between it and its convex hull. The cuts
//! stay open, so a piece is the hull of the surface alone.

use glam::Vec3;
use rapier3d::rayon;
use rustc_hash::FxHashMap;

use super::tunable::Piece;
use super::whole::hull;
use super::{Mesh, Unsplit, Work};

/// How often a surface is cut at most. With this and `MISSING` the pieces match
/// Studio 0.751's.
const CUTS: u32 = 6;
/// A surface with more than this share of the whole mesh's hull missing is cut.
const MISSING: f32 = 0.05;
/// Triangles this near to the hull miss nothing. (In the mesh's own units, so
/// the pieces depend on how large the mesh is made.)
const NEAR: f32 = 0.05;
/// A side of the hull is above a triangle that looks the same way to within 45
/// degrees and has a corner under it.
const ABOVE: f32 = 0.707;
/// What counts as the same plane.
const SAME: f32 = 0.001;
/// Corners in the same cube of a grid with this many to a unit are one.
const CUBES: f32 = 10_000.0;

/// What the work costs, in steps: a point of a hull, a triangle that is compared
/// with a hull and cut, and how many of the hull's sides it passes in one step.
const HULL_STEPS: usize = 500;
const TRIANGLE_STEPS: usize = 200;
const SIDES_PER_STEP: usize = 2;

/// The plane's normal and offset; a normal of zero for next to no area.
fn plane([a, b, c]: [Vec3; 3]) -> (Vec3, f32) {
    let normal = (b - c).cross(a - b);
    let area = normal.length();
    let normal = if area < 0.000_001 { Vec3::ZERO } else { normal * (1.0 / area) };
    (normal, -normal.dot(a))
}

fn volume(points: &[Vec3], triangles: &[[u32; 3]]) -> f32 {
    let six = |t: &[u32; 3]| {
        let [a, b, c] = t.map(|i| points[i as usize]);
        a.dot(b.cross(c))
    };
    (triangles.iter().map(six).sum::<f32>() * (1.0 / 6.0)).abs()
}

/// The planes of a hull's sides, eight at a time: normals, offsets.
struct Sides(Vec<[[f32; 8]; 4]>);

impl Sides {
    fn of(hull: &Piece) -> Sides {
        let mut sides = vec![[[0.0; 8]; 4]; hull.triangles.len().div_ceil(8)];
        for (k, t) in hull.triangles.iter().enumerate() {
            let (n, d) = plane(t.map(|i| hull.points[i as usize]));
            for (row, v) in sides[k / 8].iter_mut().zip([n.x, n.y, n.z, d]) {
                row[k % 8] = v;
            }
        }
        Sides(sides)
    }

    /// The side above the triangle that looks most the same way: none for a
    /// triangle that lies on the hull.
    fn above(&self, corners: [Vec3; 3]) -> Option<(Vec3, f32)> {
        let (normal, offset) = plane(corners);
        let mut nearest = (ABOVE, None);
        for [x, y, z, d] in &self.0 {
            let along: [f32; 8] = std::array::from_fn(|k| x[k] * normal.x + y[k] * normal.y + z[k] * normal.z);
            // (Sides in the same plane are above 0.999.)
            let least = nearest.0.min(0.999);
            if !along.iter().fold(false, |any, a| any | (*a > least)) {
                continue;
            }
            for k in 0..8 {
                let (n, d) = (Vec3::new(x[k], y[k], z[k]), d[k]);
                if along[k] > least && (d - offset).abs() <= SAME && (n - normal).abs().max_element() <= SAME {
                    return None;
                }
                if along[k] > nearest.0 && corners.iter().any(|p| p.dot(n) + d > SAME) {
                    nearest = (along[k], Some((n, d)));
                }
            }
        }
        nearest.1
    }
}

/// How much is missing between the surface and its hull: the prisms from each
/// triangle straight up to the hull.
fn missing(points: &[Vec3], triangles: &[[u32; 3]], hull: &Piece) -> f32 {
    /// The prism between the corners 0 to 2 and 3 to 5.
    const PRISM: [[u32; 3]; 8] = [[0, 1, 2], [3, 4, 5], [0, 3, 4], [0, 4, 1], [1, 4, 5], [1, 5, 2], [0, 3, 5], [0, 5, 2]];
    let sides = Sides::of(hull);
    let mut sum = 0.0;
    for t in triangles {
        let low = t.map(|i| points[i as usize]);
        let Some((side, offset)) = sides.above(low) else { continue };
        let up = plane(low).0;
        let high = low.map(|p| p - up * ((p.dot(side) + offset) / up.dot(side)));
        if low.iter().zip(high).any(|(p, q)| p.distance(q) > NEAR) {
            let [a, b, c] = low;
            let [d, e, f] = high;
            sum += volume(&[a, b, c, d, e, f], &PRISM);
        }
    }
    sum
}

/// Half of a surface, with the corners that are nearly in one place made one:
/// the first of them.
#[derive(Default)]
struct Half {
    mesh: Mesh,
    places: FxHashMap<[i64; 3], u32>,
}

impl Half {
    /// Adds a polygon as a fan, without the triangles that have no area.
    fn add(&mut self, polygon: &[Vec3]) {
        let mut corner = |p: Vec3| {
            *self.places.entry((p * CUBES).to_array().map(|c| c as i64)).or_insert_with(|| {
                self.mesh.points.push(p);
                self.mesh.points.len() as u32 - 1
            })
        };
        let Some((&first, rest)) = polygon.split_first() else { return };
        let first = corner(first);
        for pair in rest.windows(2) {
            let [a, b] = [corner(pair[0]), corner(pair[1])];
            if first != a && first != b && a != b {
                self.mesh.triangles.push([first, a, b]);
            }
        }
    }
}

/// Cuts across the middle of the longest side (x before y before z). What lies in
/// the cut belongs to the second half, so that the pieces match Studio 0.751's.
fn cut(points: &[Vec3], triangles: &[[u32; 3]]) -> [Mesh; 2] {
    let (lo, hi) = points.iter().fold((Vec3::INFINITY, Vec3::NEG_INFINITY), |(lo, hi), p| (lo.min(*p), hi.max(*p)));
    let size = hi - lo;
    let axis = if size.z > size.x && size.z > size.y { 2 } else { usize::from(size.y > size.x) };
    // Three points of the cut: which way they go around says which half is first.
    let middle = lo + size * 0.5;
    let [mut b, mut c] = [lo, lo];
    b[axis] = middle[axis];
    c[axis] = middle[axis];
    let (far, other) = [(1, 2), (0, 2), (0, 1)][axis];
    let larger = if axis == 0 { size.z > size.y } else { size.x > size[other] };
    let far = if larger { far } else { other };
    c[far] = hi[far];
    let (normal, offset) = plane([middle, b, c]);
    let height = |p: Vec3| p.dot(normal) + offset;

    let mut halves = [Half::default(), Half::default()];
    for t in triangles {
        let corners = t.map(|i| points[i as usize]);
        let heights = corners.map(height);
        let first = heights.map(|h| h > 0.0);
        let mut polygons = [[Vec3::ZERO; 4]; 2];
        let mut counts = [0; 2];
        for k in 0..3 {
            let (a, b) = (k, (k + 1) % 3);
            let mut push = |half: usize, p: Vec3| {
                polygons[half][counts[half]] = p;
                counts[half] += 1;
            };
            push(usize::from(!first[a]), corners[a]);
            if first[a] != first[b] {
                let share = heights[a] / (heights[a] - heights[b]);
                let p = corners[a] * (1.0 - share) + corners[b] * share;
                push(0, p);
                push(1, p);
            }
        }
        for ((half, polygon), count) in halves.iter_mut().zip(&polygons).zip(counts) {
            half.add(&polygon[..count]);
        }
    }
    halves.map(|h| h.mesh)
}

/// `whole`: the volume of the whole mesh's hull, None for the whole mesh.
fn halve(points: &[Vec3], triangles: &[[u32; 3]], cuts: u32, whole: Option<f32>, work: &Work) -> Result<Vec<Piece>, Unsplit> {
    work.spend(points.len() * HULL_STEPS)?;
    let Some(around) = hull(points) else { return Ok(Vec::new()) };
    if cuts < CUTS {
        work.spend(triangles.len() * (TRIANGLE_STEPS + around.triangles.len() / SIDES_PER_STEP))?;
        let whole = whole.unwrap_or_else(|| volume(&around.points, &around.triangles));
        if whole > 0.0 && missing(points, triangles, &around) / whole > MISSING {
            let [a, b] = cut(points, triangles);
            let half = |m: &Mesh| halve(&m.points, &m.triangles, cuts + 1, Some(whole), work);
            let (first, second) = rayon::join(|| half(&a), || half(&b));
            let mut pieces = first?;
            pieces.extend(second?);
            return Ok(pieces);
        }
    }
    // Once more from its own corners (it moves some of them by a step), so that the
    // pieces match Studio 0.751's.
    Ok(hull(&around.points).into_iter().collect())
}

/// The pieces of a mesh; `points`: its triangles, three each, all finite.
pub fn split(points: &[Vec3], work: &Work) -> Result<Vec<Piece>, Unsplit> {
    let triangles: Vec<[u32; 3]> = (0..points.len() as u32 / 3).map(|t| [3 * t, 3 * t + 1, 3 * t + 2]).collect();
    let pieces = halve(points, &triangles, 0, None, work)?;
    if pieces.is_empty() { Err(Unsplit::NoSurface) } else { Ok(pieces) }
}
