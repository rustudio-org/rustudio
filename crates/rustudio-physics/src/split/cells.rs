//! Space divided among spheres: a point belongs to the sphere it is deepest
//! in (or least far out of), which makes convex cells: a power diagram
//! (Aurenhammer, 1987).
//!
//! The cells come from a hull in four dimensions, made by Quickhull (Barber,
//! Dobkin and Huhdanpaa, 1996) in whole numbers: spheres
//! that meet in one corner by the dozen, as those around a regular mesh do,
//! can't make it contradict itself.

use glam::{DVec3, Vec3};
use rustc_hash::FxHashMap;

use super::{Unsplit, Work};

type I4 = [i64; 4];
const NONE: u32 = u32::MAX;
/// The most facets the hull may have (0.3 GB).
const MOST_FACETS: usize = 1 << 21;

struct Facet {
    normal: [i128; 4],
    offset: i128,
    v: [u32; 4],
    /// The facet opposite each corner.
    next_to: [u32; 4],
    first: u32,
    last: u32,
    farthest: u32,
    distance: i128,
    alive: bool,
}

/// `n · p + d = 0` in space.
#[derive(Clone, Copy, Debug)]
pub struct Plane {
    pub normal: Vec3,
    pub offset: f32,
}

impl Plane {
    /// How far `p` is outside, in lengths of the normal. (Added up in this order
    /// because where a cut ends up hangs on the rounding.)
    pub fn height(&self, p: Vec3) -> f32 {
        let n = self.normal;
        (n.x * p.x + n.y * p.y) + (n.z * p.z + self.offset)
    }
}

#[derive(Default)]
pub struct Cells {
    pub corners: Vec<Vec3>,
    /// By cell: the cells it touches, the planes between them (outward) and
    /// its corners, none for a sphere without a cell.
    pub neighbours: Vec<Vec<u32>>,
    pub planes: Vec<Vec<Plane>>,
    pub corners_of: Vec<Vec<u32>>,
}

fn above(f: &Facet, p: &I4) -> i128 {
    f.normal[0] * i128::from(p[0]) + f.normal[1] * i128::from(p[1]) + f.normal[2] * i128::from(p[2]) + f.normal[3] * i128::from(p[3]) + f.offset
}

fn facet(points: &[I4], v: [u32; 4], next_to: [u32; 4]) -> Facet {
    let p = v.map(|i| points[i as usize]);
    let [a, b, c]: [I4; 3] = std::array::from_fn(|k| std::array::from_fn(|i| p[k + 1][i] - p[0][i]));
    let det = |x: usize, y: usize, z: usize| {
        i128::from(b[y] * c[z] - b[z] * c[y]) * i128::from(a[x]) - i128::from(b[x] * c[z] - b[z] * c[x]) * i128::from(a[y])
            + i128::from(b[x] * c[y] - b[y] * c[x]) * i128::from(a[z])
    };
    let normal = [det(1, 2, 3), -det(0, 2, 3), det(0, 1, 3), -det(0, 1, 2)];
    let offset = -(0..4).map(|i| normal[i] * i128::from(p[0][i])).sum::<i128>();
    Facet { normal, offset, v, next_to, first: NONE, last: NONE, farthest: NONE, distance: i128::MIN, alive: true }
}

/// Four points that span the three widest axes. (Where many spheres meet in one
/// corner, the cells hang on which.)
fn first_corners(points: &[I4], axes: [usize; 3], low: [u32; 3], high: [u32; 3]) -> Option<[u32; 4]> {
    let mut picks = [low, high].concat();
    picks.sort_unstable();
    picks.dedup();
    let at = |i: u32| axes.map(|a| points[i as usize][a]);
    let (a, b) = (low[0], high[0]);
    if a == b {
        return None;
    }
    let (pa, pb) = (at(a), at(b));
    let dx = pb[0] - pa[0];
    let dy = if dx == 0 && pb[1] == pa[1] { pb[2] - pa[2] } else { pb[1] - pa[1] };
    let from_line = |i: u32| {
        let p = at(i);
        (p[1] - pa[1]) * -dx + (p[0] - pa[0]) * dy
    };
    let extreme = |value: &dyn Fn(u32) -> i128| {
        let all = 0..points.len() as u32;
        let least = all.clone().rev().min_by_key(|&i| value(i))?;
        if value(least) < 0 {
            return Some(least);
        }
        let most = all.rev().max_by_key(|&i| value(i))?;
        (value(most) > 0).then_some(most)
    };
    let c = match picks.iter().find(|&&i| i != a && i != b && from_line(i) != 0) {
        Some(&i) => i,
        None => extreme(&|i| from_line(i).into())?,
    };
    let pc = at(c);
    let (u, v) = ([0, 1, 2].map(|k| pb[k] - pa[k]), [0, 1, 2].map(|k| pc[k] - pa[k]));
    let n = [u[1] * v[2] - u[2] * v[1], u[2] * v[0] - u[0] * v[2], u[0] * v[1] - u[1] * v[0]];
    let from_plane = |i: u32| {
        let p = at(i);
        (0..3).map(|k| i128::from(n[k]) * i128::from(p[k] - pa[k])).sum::<i128>()
    };
    let d = match picks.iter().find(|&&i| i != a && i != b && i != c && from_plane(i) != 0) {
        Some(&i) => i,
        None => extreme(&from_plane)?,
    };
    Some(if from_plane(d) > 0 { [b, a, c, d] } else { [a, b, c, d] })
}

/// The facets of the hull. There is none for points in one hyperplane.
fn hull(points: &[I4], extent: [f32; 4], work: &Work) -> Result<Vec<Facet>, Unsplit> {
    let mut axes = [0, 1, 2, 3];
    axes.sort_by(|&a, &b| extent[b].total_cmp(&extent[a]));
    let axes = [axes[0], axes[1], axes[2]];
    let first = |better: &dyn Fn(i64, i64) -> bool| {
        axes.map(|a| {
            let mut best = 0;
            for (i, p) in points.iter().enumerate() {
                if better(p[a], points[best][a]) {
                    best = i;
                }
            }
            best as u32
        })
    };
    let [mut a, mut b, c, d] = first_corners(points, axes, first(&|p, q| p < q), first(&|p, q| p > q)).ok_or(Unsplit::NoSurface)?;
    let base = facet(points, [a, b, c, d], [NONE; 4]);
    let (mut least, mut most) = ((0, above(&base, &points[0])), (0, above(&base, &points[0])));
    for (i, p) in points.iter().enumerate().skip(1) {
        let h = above(&base, p);
        if h < least.1 {
            least = (i as u32, h);
        }
        if h > most.1 {
            most = (i as u32, h);
        }
    }
    let mut e = least.0;
    if least.1 >= 0 {
        if most.1 <= 0 {
            return Err(Unsplit::NoSurface);
        }
        (a, b, e) = (b, a, most.0);
    }
    let mut facets = vec![
        facet(points, [b, c, d, e], [1, 2, 3, 4]),
        facet(points, [a, c, e, d], [0, 2, 4, 3]),
        facet(points, [a, b, d, e], [0, 1, 3, 4]),
        facet(points, [a, b, e, c], [0, 1, 4, 2]),
        facet(points, [a, b, c, d], [0, 1, 2, 3]),
    ];
    let mut next = vec![NONE; points.len()];
    // Hands a point to the first facet it is outside of.
    let give = |facets: &mut [Facet], next: &mut [u32], i: u32| {
        for f in facets {
            let h = above(f, &points[i as usize]);
            if h > 0 {
                if f.first == NONE {
                    f.last = i;
                }
                next[i as usize] = f.first;
                f.first = i;
                if h > f.distance {
                    (f.distance, f.farthest) = (h, i);
                }
                return;
            }
        }
    };
    for i in 0..points.len() as u32 {
        if ![a, b, c, d, e].contains(&i) {
            give(&mut facets, &mut next, i);
        }
    }
    let mut open = Vec::new();
    let mut rim: Vec<(u32, usize)> = Vec::new();
    let mut ridges: FxHashMap<[u32; 3], (u32, usize)> = FxHashMap::default();
    let mut at = 0;
    let mut crowded = 65536;
    while at < facets.len() {
        if !facets[at].alive || facets[at].first == NONE {
            at += 1;
            continue;
        }
        let top = facets[at].farthest;
        let p = points[top as usize];
        let (outside, mut last) = (facets[at].first, facets[at].last);
        rim.clear();
        open.clear();
        open.push(at as u32);
        while let Some(f) = open.pop() {
            if !facets[f as usize].alive {
                continue;
            }
            if f as usize != at && facets[f as usize].first != NONE {
                next[last as usize] = facets[f as usize].first;
                last = facets[f as usize].last;
            }
            facets[f as usize].alive = false;
            for g in facets[f as usize].next_to {
                let other = &facets[g as usize];
                if above(other, &p) <= 0 {
                    let k = (0..4).find(|&k| other.next_to[k] == f).expect("facets share a ridge");
                    rim.push((g, k));
                } else {
                    open.push(g);
                }
            }
        }
        if facets.len() + rim.len() > MOST_FACETS {
            return Err(Unsplit::TooMuchWork);
        }
        work.spend(rim.len() * 200)?;
        let base = facets.len();
        ridges.clear();
        for &(g, k) in &rim {
            const RIDGE: [[usize; 3]; 4] = [[1, 2, 3], [0, 3, 2], [0, 1, 3], [0, 2, 1]];
            let v = RIDGE[k].map(|i| facets[g as usize].v[i]);
            let new = facets.len() as u32;
            facets[g as usize].next_to[k] = new;
            facets.push(facet(points, [v[0], v[1], v[2], top], [NONE, NONE, NONE, g]));
            for side in 0..3 {
                let mut key = [v[(side + 1) % 3], v[(side + 2) % 3], top];
                key.sort_unstable();
                if let Some((f, s)) = ridges.remove(&key) {
                    facets[f as usize].next_to[s] = new;
                    facets[new as usize].next_to[side] = f;
                } else {
                    ridges.insert(key, (new, side));
                }
            }
        }
        let (mut i, mut given) = (outside, 0);
        while i != NONE {
            let after = next[i as usize];
            given += 1;
            if i != top {
                give(&mut facets[base..], &mut next, i);
            }
            i = after;
        }
        work.spend(given * rim.len())?;
        at += 1;
        // Most facets are soon gone: make room, in the same order.
        if facets.len() > crowded {
            let mut place = vec![NONE; facets.len()];
            let mut n = 0;
            for (f, place) in facets.iter().zip(&mut place).filter(|(f, _)| f.alive) {
                debug_assert!(f.next_to.iter().all(|&g| facets[g as usize].alive));
                *place = n;
                n += 1;
            }
            at = place[..at].iter().filter(|&&p| p != NONE).count();
            facets.retain(|f| f.alive);
            for g in facets.iter_mut().flat_map(|f| &mut f.next_to) {
                *g = place[*g as usize];
            }
            crowded = facets.len() * 2 + 65536;
        }
    }
    Ok(facets)
}

impl Cells {
    /// The cells of spheres (centre, radius) in the box from -1 to 1.
    pub fn new(spheres: &[(Vec3, f32)], work: &Work) -> Result<Cells, Unsplit> {
        let n = spheres.len();
        let largest = spheres.iter().map(|s| s.1).fold(0.0, f32::max);
        // Cell corners are the hyperplanes through these points and the sides of the
        // box. (The mesh stays clear of those, so they cut nothing.)
        let mut lifted: Vec<[f32; 4]> = spheres
            .iter()
            .map(|&(c, r)| {
                let h = (r * r - (c.x * c.x + c.y * c.y + c.z * c.z)) - (largest * largest + 1.0);
                [(c.x + c.x) / h, (c.y + c.y) / h, (c.z + c.z) / h, -1.0 / h]
            })
            .collect();
        lifted.extend([[1.0, 0.0, 0.0, 0.0], [-1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, -1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, -1.0, 0.0]]);
        let (mut lo, mut hi) = ([f32::MAX; 4], [f32::MIN; 4]);
        for p in &lifted {
            for k in 0..4 {
                lo[k] = lo[k].min(p[k]);
                hi[k] = hi[k].max(p[k]);
            }
        }
        const FINE: f64 = ((1 << 26) - 1) as f64;
        let middle: [f32; 4] = std::array::from_fn(|k| ((f64::from(lo[k]) + f64::from(hi[k])) * 0.5) as f32);
        let scale: [f32; 4] = std::array::from_fn(|k| (2.0 / (f64::from(hi[k]) - f64::from(lo[k]))) as f32);
        let points: Vec<I4> = lifted.iter().map(|p| std::array::from_fn(|k| (f64::from((p[k] - middle[k]) * scale[k]).clamp(-1.0, 1.0) * FINE) as i64)).collect();
        let facets = hull(&points, std::array::from_fn(|k| hi[k] - lo[k]), work)?;

        let mut cells = Cells { corners: Vec::new(), neighbours: vec![Vec::new(); n], planes: Vec::with_capacity(n), corners_of: vec![Vec::new(); n] };
        for f in facets.iter().filter(|f| f.alive) {
            for &i in &f.v {
                if (i as usize) < n {
                    cells.neighbours[i as usize].extend(f.v.iter().filter(|&&j| j != i && (j as usize) < n));
                }
            }
            let across: [f64; 4] = std::array::from_fn(|k| f.normal[k] as f64 * f64::from(scale[k]));
            let offset = f.offset as f64 / FINE - (0..4).map(|k| across[k] * f64::from(middle[k])).sum::<f64>();
            if offset < 0.0 {
                let corner = cells.corners.len() as u32;
                cells.corners.push((DVec3::new(across[0], across[1], across[2]) / offset).as_vec3());
                for &i in f.v.iter().filter(|&&i| (i as usize) < n) {
                    cells.corners_of[i as usize].push(corner);
                }
            }
        }
        for (i, near) in cells.neighbours.iter_mut().enumerate() {
            near.sort_unstable();
            near.dedup();
            let (c, r) = spheres[i];
            cells.planes.push(
                near.iter()
                    .map(|&j| {
                        let (o, s) = spheres[j as usize];
                        let normal = o - c;
                        let offset = (normal.x * normal.x + normal.y * normal.y + normal.z * normal.z + (r * r - s * s)) * -0.5;
                        Plane { normal, offset: (offset - normal.z * c.z) - (normal.x * c.x + normal.y * c.y) }
                    })
                    .collect(),
            );
        }
        Ok(cells)
    }
}
