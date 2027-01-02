//! CollisionFidelity.Default for unions: the piece whose hull fills in the most
//! is cut in half across its longest side, again and again, until little is
//! filled in. What a cut parts becomes pieces of its own.
//!
//! There are as many pieces as in Studio 0.751 for every union recorded, and most
//! are the same.

use glam::{DVec2, DVec3, Vec3};
use rustc_hash::FxHashMap;

use super::heap::Heap;
use super::solids::root;
use super::tunable::Piece;
use super::{Unsplit, Work};

/// The most pieces.
const MOST: usize = 256;
/// How much all hulls together, and one of them, may fill in: shares of the
/// union's volume.
const FILLED: f64 = 0.2;
const FILLED_BY_ONE: f64 = 0.05;
/// Corners this near a cut (of the longest side) are on it.
const HAIR: f64 = 1e-6;
/// Less than this share of the union's volume is none.
const TINY: f64 = 1e-9;

/// Where a solid was cut: its open side, as the edges around it.
#[derive(Clone, Default)]
struct Cap {
    axis: usize,
    at: f64,
    edges: Vec<[DVec3; 2]>,
}

/// Part of the union: its surface, and the caps that close it.
#[derive(Clone, Default)]
struct Solid {
    /// The corners of all polygons, and where each one ends.
    corners: Vec<DVec3>,
    ends: Vec<u32>,
    caps: Vec<Cap>,
}

struct Part {
    solid: Solid,
    piece: Piece,
}

fn bits(p: DVec3) -> [u64; 3] {
    // (Adding zero makes -0 the same place as 0.)
    (p + 0.0).to_array().map(f64::to_bits)
}

/// The same for both directions of an edge.
fn key(a: DVec3, b: DVec3) -> [[u64; 3]; 2] {
    let (a, b) = (bits(a), bits(b));
    if a < b { [a, b] } else { [b, a] }
}

/// Where the edge meets the plane, the same from both ends.
fn crossing(a: DVec3, b: DVec3, axis: usize, at: f64) -> DVec3 {
    let (a, b) = if bits(a) < bits(b) { (a, b) } else { (b, a) };
    let mut p = a + (b - a) * ((at - a[axis]) / (b[axis] - a[axis]));
    p[axis] = at;
    p
}

/// The other two axes, so that a loop around a face that looks along `axis` has
/// a positive area.
fn flat(p: DVec3, axis: usize) -> DVec2 {
    DVec2::new(p[(axis + 1) % 3], p[(axis + 2) % 3])
}

fn area(edges: &[[DVec3; 2]], axis: usize) -> f64 {
    edges.iter().map(|&[a, b]| flat(a, axis).perp_dot(flat(b, axis))).sum::<f64>() * 0.5
}

impl Solid {
    fn polygons(&self) -> impl Iterator<Item = &[DVec3]> {
        let mut from = 0;
        self.ends.iter().map(move |&to| &self.corners[std::mem::replace(&mut from, to as usize)..to as usize])
    }

    fn push(&mut self, polygon: impl IntoIterator<Item = DVec3>) {
        self.corners.extend(polygon);
        self.ends.push(self.corners.len() as u32);
    }

    /// The work of going through it.
    fn size(&self) -> usize {
        self.corners.len() + self.caps.iter().map(|c| c.edges.len() * 2).sum::<usize>()
    }

    fn points(&self) -> impl Iterator<Item = DVec3> + '_ {
        self.corners.iter().copied().chain(self.caps.iter().flat_map(|c| c.edges.as_flattened()).copied())
    }

    /// The flow of (x, 0, 0) out of it.
    fn volume(&self) -> f64 {
        let middle = self.corners.first().map_or(0.0, |p| p.x);
        let mut sum = 0.0;
        for p in self.polygons() {
            for k in 1..p.len() - 1 {
                let (u, v) = (p[k] - p[0], p[k + 1] - p[0]);
                sum += (u.y * v.z - u.z * v.y) * ((p[0].x + p[k].x + p[k + 1].x) / 3.0 - middle);
            }
        }
        sum * 0.5 + self.caps.iter().filter(|c| c.axis == 0).map(|c| area(&c.edges, 0) * (c.at - middle)).sum::<f64>()
    }

    /// What is below the plane and what is above it.
    fn cut(&self, axis: usize, at: f64, hair: f64) -> [Solid; 2] {
        let side = |p: DVec3| {
            let h = p[axis] - at;
            if h.abs() <= hair { 0 } else if h < 0.0 { -1 } else { 1 }
        };
        let mut halves = [Solid::default(), Solid::default()];
        // The edges in the plane, by half.
        let mut open: [Vec<[DVec3; 2]>; 2] = Default::default();
        for p in self.polygons() {
            let (low, high) = p.iter().map(|&p| side(p)).fold((1, -1), |(l, h), s| (l.min(s), h.max(s)));
            if low < 0 && high > 0 {
                for (half, sign) in [(0, -1), (1, 1)] {
                    let from = halves[half].corners.len();
                    for (k, &a) in p.iter().enumerate() {
                        let b = p[(k + 1) % p.len()];
                        if side(a) != -sign {
                            halves[half].corners.push(a);
                        }
                        if side(a) * side(b) < 0 {
                            halves[half].corners.push(crossing(a, b, axis, at));
                        }
                    }
                    let to = halves[half].corners.len();
                    halves[half].ends.push(to as u32);
                    let made = &halves[half].corners[from..to];
                    open[half].extend(in_plane(made, |p| side(p) == 0));
                }
                continue;
            }
            // One in the plane goes below, so that the pieces match Studio 0.751's. If it
            // closed what is above, a cap takes its place there, and below it
            // is a flap that only widens the hull.
            let half = usize::from(high > 0);
            halves[half].push(p.iter().copied());
            open[half].extend(in_plane(p, |p| side(p) == 0));
        }
        for cap in &self.caps {
            if cap.axis == axis {
                halves[usize::from(cap.at > at)].caps.push(cap.clone());
                continue;
            }
            // Where the cap itself is cut: along the line in both planes, as
            // the ends of what is covered and how often.
            let along = 3 - axis - cap.axis;
            let mut parts: [Vec<[DVec3; 2]>; 2] = Default::default();
            let mut covered: [Vec<(f64, i32, DVec3)>; 2] = Default::default();
            for &[a, b] in &cap.edges {
                let (below_a, below_b) = (side(a) < 0, side(b) < 0);
                match (below_a, below_b) {
                    (true, true) => parts[0].push([a, b]),
                    (false, false) if side(a) == 0 && side(b) == 0 => {
                        covered[1].extend([(a[along], 1, a), (b[along], -1, b)]);
                    }
                    (false, false) => parts[1].push([a, b]),
                    _ => {
                        let p = if side(a) == 0 { a } else if side(b) == 0 { b } else { crossing(a, b, axis, at) };
                        for (half, below) in [(0, true), (1, false)] {
                            let part = if below_a == below { [a, p] } else { [p, b] };
                            if bits(part[0]) != bits(part[1]) {
                                parts[half].push(part);
                            }
                        }
                        // What leaves below comes back along the line.
                        let sign = if below_a { 1 } else { -1 };
                        covered[0].push((p[along], sign, p));
                        covered[1].push((p[along], -sign, p));
                    }
                }
            }
            for (half, mut covered) in covered.into_iter().enumerate() {
                covered.sort_by(|a, b| a.0.total_cmp(&b.0));
                let mut times = 0;
                for w in covered.windows(2) {
                    times += w[0].1;
                    if times != 0 && w[1].0 - w[0].0 > hair {
                        let edge = if times > 0 { [w[0].2, w[1].2] } else { [w[1].2, w[0].2] };
                        parts[half].push(edge);
                        open[half].push(edge);
                    }
                }
            }
            for (half, edges) in parts.into_iter().enumerate() {
                if !edges.is_empty() {
                    halves[half].caps.push(Cap { edges, ..*cap });
                }
            }
        }
        for (half, open) in halves.iter_mut().zip(open) {
            // The cap goes around the other way. Edges there and back are none.
            let mut times: FxHashMap<_, i32> = FxHashMap::default();
            let sign = |a: DVec3, b: DVec3| if bits(a) < bits(b) { 1 } else { -1 };
            for &[a, b] in &open {
                *times.entry(key(a, b)).or_default() += sign(a, b);
            }
            let edges: Vec<_> = open
                .into_iter()
                .filter(|&[a, b]| {
                    let left = times.get_mut(&key(a, b)).expect("counted above");
                    let keep = *left * sign(a, b) > 0;
                    *left -= if keep { sign(a, b) } else { 0 };
                    keep
                })
                .map(|[a, b]| [b, a])
                .collect();
            if !edges.is_empty() {
                half.caps.push(Cap { axis, at, edges });
            }
        }
        halves
    }

    /// The solids in it that don't hang together. A single one stays as it is.
    fn apart(self, tiny: f64, work: &Work) -> Result<Vec<Solid>, Unsplit> {
        // Polygons and then the edges of caps, joined where they share a corner.
        let polygons = self.ends.len();
        let count = polygons + self.caps.iter().map(|c| c.edges.len()).sum::<usize>();
        let mut sets: Vec<u32> = (0..count as u32).collect();
        let mut at_corner = FxHashMap::default();
        let all = self.polygons().chain(self.caps.iter().flat_map(|c| &c.edges).map(|e| &e[..]));
        for (i, corners) in all.enumerate() {
            for &p in corners {
                join(&mut sets, *at_corner.entry(bits(p)).or_insert(i as u32), i as u32);
            }
        }
        let mut first = polygons as u32;
        for cap in &self.caps {
            join_holes(cap, first, &mut sets, work)?;
            first += cap.edges.len() as u32;
        }
        let mut number = FxHashMap::default();
        let of: Vec<usize> = (0..count as u32)
            .map(|i| {
                let next = number.len();
                *number.entry(root(&mut sets, i)).or_insert(next)
            })
            .collect();
        if number.len() == 1 {
            return Ok(vec![self]);
        }
        let mut out = vec![Solid::default(); number.len()];
        for (p, &i) in self.polygons().zip(&of) {
            out[i].push(p.iter().copied());
        }
        let mut of = of[polygons..].iter();
        for cap in &self.caps {
            for (edge, &i) in cap.edges.iter().zip(&mut of) {
                let caps = &mut out[i].caps;
                if caps.last().is_none_or(|c| (c.axis, c.at) != (cap.axis, cap.at)) {
                    caps.push(Cap { edges: Vec::new(), ..*cap });
                }
                caps.last_mut().expect("just made").edges.push(*edge);
            }
        }
        let (mut solids, rest): (Vec<_>, Vec<_>) = out.into_iter().map(|s| (s.volume(), s)).partition(|s| s.0 > tiny);
        if solids.len() < 2 {
            return Ok(vec![self]);
        }
        // A hollow is part of the solid around it. Flaps are left out.
        let boxes: Vec<_> = solids.iter().map(|s| s.1.bounds()).collect();
        work.spend(rest.len() * boxes.len() * 4)?;
        for (_, hollow) in rest.into_iter().filter(|s| s.0 < -tiny) {
            let Some(p) = hollow.points().next() else { continue };
            let around = (0..boxes.len()).filter(|&i| boxes[i].0.cmple(p).all() && boxes[i].1.cmpge(p).all());
            if let Some(i) = around.min_by(|&a, &b| solids[a].0.total_cmp(&solids[b].0)) {
                let s = &mut solids[i].1;
                let base = s.corners.len() as u32;
                s.corners.extend(hollow.corners);
                s.ends.extend(hollow.ends.iter().map(|e| e + base));
                s.caps.extend(hollow.caps);
            }
        }
        Ok(solids.into_iter().map(|s| s.1).collect())
    }

    fn bounds(&self) -> (DVec3, DVec3) {
        self.points().fold((DVec3::INFINITY, DVec3::NEG_INFINITY), |(lo, hi), p| (lo.min(p), hi.max(p)))
    }

    /// Its hull, and how much of that it leaves empty.
    fn hull(self) -> Option<(Part, f64)> {
        let mut seen = rustc_hash::FxHashSet::default();
        let points: Vec<Vec3> = self.points().map(|p| p.as_vec3() + 0.0).filter(|p| seen.insert(p.to_array().map(f32::to_bits))).collect();
        let piece = Piece::around(&points).filter(|p| p.points.len() > 3)?;
        let from = piece.points[0].as_dvec3();
        let volume: f64 = piece.triangles.iter().map(|t| t.map(|i| piece.points[i as usize].as_dvec3() - from)).map(|[a, b, c]| a.dot(b.cross(c))).sum::<f64>() / 6.0;
        let filled = (volume - self.volume()).abs();
        (volume > 0.0).then_some((Part { solid: self, piece }, filled))
    }
}

/// The edges of a polygon that lie in the plane.
fn in_plane<'a>(p: &'a [DVec3], on: impl Fn(DVec3) -> bool + 'a) -> impl Iterator<Item = [DVec3; 2]> + 'a {
    (0..p.len()).map(|k| [p[k], p[(k + 1) % p.len()]]).filter(move |&[a, b]| on(a) && on(b) && bits(a) != bits(b))
}

fn join(sets: &mut [u32], a: u32, b: u32) {
    let (a, b) = (root(sets, a), root(sets, b));
    sets[a.max(b) as usize] = a.min(b);
}

/// Joins each hole in a cap to what is around it: whatever is next to its
/// outermost corner.
fn join_holes(cap: &Cap, first: u32, sets: &mut [u32], work: &Work) -> Result<(), Unsplit> {
    let mut loops: FxHashMap<u32, (f64, DVec2, u32)> = FxHashMap::default();
    let edge = |[a, b]: [DVec3; 2]| (flat(a, cap.axis), flat(b, cap.axis));
    for (i, e) in cap.edges.iter().enumerate() {
        let (a, b) = edge(*e);
        let set = loops.entry(root(sets, first + i as u32)).or_insert((0.0, a, first + i as u32));
        set.0 += a.perp_dot(b);
        if a.x > set.1.x {
            set.1 = a;
        }
    }
    // (A cap's loops go the way its outside is seen from, holes the other.)
    if loops.len() < 2 {
        return Ok(());
    }
    let up = cap.edges.iter().map(|e| edge(*e)).map(|(a, b)| a.perp_dot(b)).sum::<f64>().signum();
    let mut holes: Vec<_> = loops.into_iter().filter(|(_, l)| l.0 * up < 0.0).collect();
    holes.sort_unstable_by_key(|h| h.0);
    work.spend(holes.len() * cap.edges.len() * 4)?;
    for (_, (_, p, member)) in holes {
        let mut next = (f64::MAX, None);
        for (i, e) in cap.edges.iter().enumerate() {
            let (a, b) = edge(*e);
            if (a.y > p.y) != (b.y > p.y) {
                let x = a.x + (b.x - a.x) * ((p.y - a.y) / (b.y - a.y));
                if x > p.x && x < next.0 && root(sets, first + i as u32) != root(sets, member) {
                    next = (x, Some(first + i as u32));
                }
            }
        }
        if let Some(i) = next.1 {
            join(sets, i, member);
        }
    }
    Ok(())
}

/// The pieces of a union with these triangles (three points each).
pub fn split(points: &[Vec3], work: &Work) -> Result<Vec<Piece>, Unsplit> {
    work.spend(points.len() * 100)?;
    let mut whole = Solid::default();
    for t in points.as_chunks::<3>().0 {
        let [a, b, c] = t.map(|p| p.as_dvec3());
        if a != b && b != c && c != a {
            whole.push([a, b, c]);
        }
    }
    let (lo, hi) = whole.bounds();
    let volume = whole.volume().abs();
    if whole.ends.is_empty() || !(hi - lo).is_finite() {
        return Err(Unsplit::NoSurface);
    }
    let hair = (hi - lo).max_element() * HAIR;
    work.spend(whole.size() * 400)?;
    let (part, filled) = whole.hull().ok_or(Unsplit::NoSurface)?;
    let mut total = filled;
    let mut parts = vec![Some(part)];
    let mut heap = Heap::default();
    heap.push(-filled as f32, 0usize);
    while let Some(&(cost, top)) = heap.as_slice().first() {
        let (count, filled) = (heap.as_slice().len(), f64::from(-cost));
        if count >= MOST || total <= volume * FILLED && filled <= volume * FILLED_BY_ONE {
            break;
        }
        let part = parts[top].as_ref().expect("only what is left is on the heap");
        work.spend(part.solid.size() * 400)?;
        let (lo, hi) = part.piece.bounds();
        let side = hi - lo;
        let axis = if side.x >= side.y && side.x >= side.z { 0 } else if side.y >= side.z { 1 } else { 2 };
        let mut halves = part.solid.cut(axis, f64::from((lo[axis] + hi[axis]) * 0.5), hair);
        // (Above first: between equal ones the order decides.)
        halves.reverse();
        if halves.iter().any(|h| h.ends.is_empty()) {
            break;
        }
        let mut solids = Vec::new();
        for half in &halves {
            solids.append(&mut half.clone().apart(volume * TINY, work)?);
        }
        if count - 1 + solids.len() > MOST {
            solids = halves.into();
        }
        total -= filled;
        heap.pop();
        parts[top] = None;
        for solid in solids {
            let volume = solid.volume().abs();
            let Some((part, filled)) = solid.hull() else {
                total += volume;
                continue;
            };
            total += filled;
            heap.push(-filled as f32, parts.len());
            parts.push(Some(part));
        }
    }
    Ok(heap.as_slice().iter().filter_map(|w| parts[w.1].take()).map(|p| p.piece).collect())
}
