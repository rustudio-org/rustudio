//! CollisionFidelity.PreciseConvexDecomposition: HACD (hacd.rs and
//! hacd_hull.rs) with the changes that make its pieces match Studio 0.751's. Those are all in
//! here:
//!
//! - What counts as a point, a line and a plane has a size, and faces in one
//!   plane are seen together.
//! - Hulls can be flat, and flat ones grow in their plane.
//! - What a hull adds to the surface is measured from points spread over the
//!   surface, and for a flat hull it is an area.
//! - Large meshes are merged in groups first.

use glam::DVec3;
use rustc_hash::{FxHashMap, FxHashSet};

use super::hacd::{Graph, LIMIT, SIZE};
use super::hacd_hull::{Face, Hull};
use super::ring::NONE;
use super::{Unsplit, Work};

/// The smallest difference in a mesh that is `SIZE` large, and the one between
/// numbers that should be equal.
const LINE: f64 = 0.1;
const EQUAL: f64 = LINE / SIZE;
/// Triangles with more than twice this area, or points that make more than six
/// times this volume with one, are far from being flat.
const AREA: f64 = SIZE * SIZE * EQUAL;
const VOLUME: f64 = SIZE * AREA;
/// How much the cosine of the angle between two directions may be off.
const ANGLE: f64 = 0.001;
/// How far apart the points on the surface are.
const APART: f64 = 30.0;
/// How often a hull that broke is built again from its corners.
const AGAIN: u32 = 2;
/// Meshes with more triangles than this are merged in groups first: this many
/// times, and every time in groups of half as many triangles.
const MANY: usize = 500;
const GROUPINGS: u32 = 4;

fn unit(v: DVec3) -> DVec3 {
    let length = v.length();
    if length == 0.0 { v } else { v / length }
}

/// A triangle's normal, twice as long as its area.
#[derive(Clone, Copy)]
pub struct Area {
    pub normal: DVec3,
    /// The same with a length of one.
    pub unit: DVec3,
    /// It is no more than a line or a point.
    pub narrow: bool,
}

impl Area {
    pub fn of([a, b, c]: [DVec3; 3]) -> Area {
        let normal = (b - a).cross(c - a);
        let double = normal.length();
        let sides = [b - a, c - b, a - c].map(DVec3::length);
        let shortest = sides[0].min(sides[1]).min(sides[2]);
        let longest = sides[0].max(sides[1]).max(sides[2]);
        let narrow = double == 0.0 || double <= AREA && (double < LINE || shortest < LINE || double / longest < LINE);
        Area { normal, unit: unit(normal), narrow }
    }
}

/// For every point the first one in the same place.
pub fn same_points(points: &[DVec3]) -> Vec<u32> {
    let mut firsts: FxHashMap<[i64; 3], Vec<u32>> = FxHashMap::default();
    let mut same = Vec::with_capacity(points.len());
    for (i, p) in (0..).zip(points) {
        let [x, y, z] = (*p / LINE).floor().as_i64vec3().to_array();
        let around = (0..27).filter_map(|k| firsts.get(&[x + k % 3 - 1, y + k / 3 % 3 - 1, z + k / 9 - 1]));
        let first = around.flatten().copied().filter(|&o| points[o as usize].distance(*p) <= LINE).min();
        same.push(first.unwrap_or(i));
        if first.is_none() {
            firsts.entry([x, y, z]).or_default().push(i);
        }
    }
    same
}

/// The plane of the first of the faces that share it.
#[derive(Clone, Copy)]
pub struct Plane {
    number: u32,
    at: [DVec3; 3],
    area: Area,
}

/// What a point sees of a hull.
pub enum Sight {
    Hidden,
    Seen,
    /// The hull is flat, and the point is in its plane.
    Flat,
}

impl Face {
    /// Six times the volume between the face and a point (negative if the point
    /// sees the face), and whether the point is in its plane.
    fn volume(&self, point: DVec3) -> (f64, bool) {
        let [a, b, c] = self.at;
        let volume = self.area.normal.dot(a - point);
        if self.area.narrow || volume.abs() < LINE {
            return (volume, true);
        }
        if volume.abs() > VOLUME {
            return (volume, false);
        }
        let above = self.area.unit.dot(point - a).abs();
        let beside_c = unit((a - point).cross(b - point)).dot(c - a).abs();
        let beside_b = unit((a - point).cross(c - point)).dot(b - a).abs();
        (volume, above.min(beside_b).min(beside_c) < LINE)
    }

    /// How far a point is behind the face, and whether it is in its plane. A
    /// narrow face has no front.
    fn behind(&self, point: DVec3) -> (f64, bool) {
        let [a, b, c] = self.at;
        if !self.area.narrow {
            let behind = self.area.unit.dot(a - point);
            return (behind, behind.abs() < LINE);
        }
        let along = if (b - a).length() < LINE { c - a } else { b - a };
        let around = along.cross(a - point);
        if around.length() < LINE { (0.0, true) } else { (unit(along.cross(around)).dot(a - point).abs(), false) }
    }

    fn holds(&self, points: [DVec3; 3]) -> bool {
        points.into_iter().all(|p| self.volume(p).1)
    }

    fn turned_like(&self, other: &Area) -> bool {
        self.area.unit.dot(other.unit) >= 1.0 - ANGLE
    }

    /// Where a ray inside the hull leaves through this face.
    fn leaves(&self, from: DVec3, along: DVec3) -> Option<f64> {
        let [mut a, b, mut c] = self.at;
        let facing = self.area.unit.dot(along);
        if facing.abs() < EQUAL {
            return None;
        }
        if facing > 0.0 {
            std::mem::swap(&mut a, &mut c);
        }
        let (ab, ac) = (b - a, c - a);
        let p = along.cross(ac);
        let whole = ab.dot(p) as f32;
        if whole <= 0.0 {
            return None;
        }
        let q = (from - a).cross(ab);
        let (u, v) = ((from - a).dot(p) as f32, along.dot(q) as f32);
        if u < 0.0 || u > whole {
            return None;
        }
        // (A ray along the edge between two faces goes through one of them.)
        let beside = v < 0.0 || u + v > whole;
        if beside && !(f64::from(v) > -LINE && f64::from(u + v) < EQUAL * f64::from(whole)) {
            return None;
        }
        let distance = ac.dot(q) / f64::from(whole);
        (distance > LINE).then_some(distance)
    }
}

/// Flat hulls, and faces in one plane.
impl Hull {
    /// Notes whether an edge's faces lie in one plane.
    pub fn look_across(&mut self, edge: u32) -> bool {
        let faces = self.edges[edge].faces;
        let flat = !faces.contains(&NONE) && self.in_one_plane(faces);
        self.edges[edge].flat = Some(flat);
        flat
    }

    fn in_one_plane(&mut self, [a, b]: [u32; 2]) -> bool {
        match (self.faces[a].plane, self.faces[b].plane) {
            (None, None) => {
                let (first, second) = (&self.faces[a], &self.faces[b]);
                if !first.holds(second.at) || !first.turned_like(&second.area) {
                    return false;
                }
                let plane = Plane { number: self.planes, at: first.at, area: first.area };
                self.planes += 1;
                self.faces[a].plane = Some(plane);
                self.faces[b].plane = Some(plane);
                true
            }
            (Some(plane), Some(other)) if plane.number == other.number => {
                for face in [a, b] {
                    let o = &mut self.faces[face];
                    if o.holds(plane.at) && !o.turned_like(&plane.area) {
                        o.plane = None;
                        return false;
                    }
                }
                true
            }
            (first, second) => {
                let (joins, plane) = if first.is_some() { (b, first) } else { (a, second) };
                let o = &mut self.faces[joins];
                let same = plane.is_some_and(|p| o.holds(p.at) && o.turned_like(&p.area));
                if same {
                    o.plane = plane;
                }
                same
            }
        }
    }

    /// What the head sees; the faces it sees are on the list then.
    pub fn look(&mut self) -> Sight {
        let point = self.corners[self.corners.head].at;
        let (mut all_flat, mut only_flat) = (true, true);
        let mut face = self.faces.head;
        for _ in 0..self.faces.len() {
            let o = &self.faces[face];
            let (behind, flat) = if self.flat { o.volume(point) } else { o.behind(point) };
            all_flat &= flat;
            if behind < 0.0 {
                only_flat &= flat;
                if !o.seen {
                    self.see(face);
                }
            }
            face = self.faces.next(face);
        }
        let nothing = self.seen.is_empty() || self.seen.len() == self.faces.len();
        if !all_flat && !only_flat && !nothing {
            return Sight::Seen;
        }
        for face in self.seen.drain(..) {
            self.faces[face].seen = false;
        }
        if all_flat { Sight::Flat } else { Sight::Hidden }
    }

    /// Whoever sees a face sees all that lie in its plane.
    fn see(&mut self, face: u32) {
        let mut next = self.seen.len();
        self.faces[face].seen = true;
        self.seen.push(face);
        while let Some(&face) = self.seen.get(next) {
            next += 1;
            for edge in self.faces[face].edges {
                if self.edges[edge].flat.unwrap_or_else(|| self.look_across(edge)) {
                    for other in self.edges[edge].faces {
                        if !self.faces[other].seen {
                            self.faces[other].seen = true;
                            self.seen.push(other);
                        }
                    }
                }
            }
        }
    }

    /// The edges of a flat hull that a point in its plane is beyond, as they are
    /// on its two sides, and the normal of the first side. None if an edge isn't
    /// one of its face's.
    fn beyond(&mut self, point: DVec3) -> Option<(Vec<[u32; 2]>, DVec3)> {
        let mut front = DVec3::ZERO;
        let mut beyond = Vec::new();
        let faces: Vec<u32> = self.faces.numbers().collect();
        for face in faces {
            let normal = self.faces[face].area.unit;
            if front == DVec3::ZERO {
                front = normal;
            }
            if normal.dot(front) < 0.0 {
                continue;
            }
            for k in 0..3 {
                let edge = self.faces[face].edges[k];
                let faces = self.edges[edge].faces;
                if faces.contains(&NONE) || self.edges[edge].flat.unwrap_or_else(|| self.look_across(edge)) {
                    continue;
                }
                let o = &self.faces[face];
                let ends = self.edges[edge].ends;
                let at = (0..3).find(|&i| {
                    let side = [o.corners[i], o.corners[(i + 1) % 3]];
                    side == ends || side == [ends[1], ends[0]]
                })?;
                let (from, to) = (o.at[at], o.at[(at + 1) % 3]);
                let normal = if o.area.narrow { o.plane.map(|p| p.area.normal) } else { Some(o.area.normal) };
                let Some(normal) = normal else { continue };
                let inside = unit((to - from).cross(normal)).dot(from - point);
                if inside < 0.0 && inside.abs() >= LINE {
                    let other = faces[usize::from(faces[0] == face)];
                    beyond.push([edge, self.part(other, edge)?]);
                }
            }
        }
        Some((beyond, front))
    }

    /// Gives a face an edge of its own in place of one it shares.
    fn part(&mut self, face: u32, edge: u32) -> Option<u32> {
        let k = self.faces[face].edges.iter().position(|e| *e == edge)?;
        for o in &mut self.edges[edge].faces {
            if *o == face {
                *o = NONE;
            }
        }
        let own = self.add_edge(self.edges[edge].ends);
        self.edges[own].faces[0] = face;
        self.faces[face].edges[k] = own;
        Some(own)
    }

    /// Joins the head, a point in the plane of a flat hull, to the edges it is
    /// beyond: on both sides.
    pub fn cover_flat(&mut self) -> bool {
        let point = self.corners.head;
        let Some((beyond, front)) = self.beyond(self.corners[point].at) else { return false };
        // An end of two of those edges isn't on the outline any more.
        let mut times: FxHashMap<u32, u32> = FxHashMap::default();
        for [edge, _] in &beyond {
            for end in self.edges[*edge].ends {
                *times.entry(end).or_default() += 1;
            }
        }
        for sides in beyond {
            for (side, edge) in sides.into_iter().enumerate() {
                let ends = self.edges[edge].ends;
                let spokes = ends.map(|end| {
                    let own = if times[&end] >= 2 { side } else { 0 };
                    if self.corners[end].flat_spokes[own] == NONE {
                        self.corners[end].flat_spokes[own] = self.add_edge([end, point]);
                    }
                    self.corners[end].flat_spokes[own]
                });
                let [a, b, c] = [ends[0], ends[1], point].map(|i| self.corners[i].at);
                let normal = if side == 0 { front } else { -front };
                let face = if unit((b - a).cross(c - a)).dot(normal) > 0.0 {
                    self.add_face([ends[0], ends[1], point], [edge, spokes[0], spokes[1]])
                } else {
                    self.add_face([ends[1], ends[0], point], [spokes[0], edge, spokes[1]])
                };
                for spoke in spokes {
                    self.join(spoke, face);
                }
                self.edges[edge].new_face = face;
                self.changed.push(edge);
            }
        }
        true
    }

    /// Twice the area of the sides that `toward` points out of; of all sides for
    /// a direction of zero.
    fn area(&self, toward: DVec3) -> f64 {
        if self.faces.len() == 0 {
            let mut at = self.corners.iter().map(|c| c.at);
            let (Some(a), Some(b), Some(c), None) = (at.next(), at.next(), at.next(), at.next()) else { return 0.0 };
            let area = Area::of([a, b, c]);
            return if area.narrow { 0.0 } else { area.normal.length() };
        }
        let counts = |a: &&Area| !a.narrow && (toward == DVec3::ZERO || a.normal.dot(toward) > 0.0);
        self.faces.iter().map(|f| &f.area).filter(counts).map(|a| a.normal.length()).sum()
    }
}

/// The planes of a hull's faces, eight at a time: normals, and a corner of each.
struct Sides<'a> {
    numbers: Vec<u32>,
    faces: Vec<&'a Face>,
    planes: Vec<[[f64; 8]; 6]>,
    /// The face that is looked at first: the one the last point was outside of.
    first: usize,
    /// How far ahead of a point each plane is.
    ahead: Vec<[f64; 8]>,
}

impl Sides<'_> {
    fn of(hull: &Hull) -> Sides<'_> {
        // Nothing is in front of a narrow face, and nothing leaves through it.
        let numbers: Vec<u32> = hull.faces.numbers().filter(|&f| !hull.faces[f].area.narrow).collect();
        let faces: Vec<&Face> = numbers.iter().map(|&f| &hull.faces[f]).collect();
        let mut planes = vec![[[0.0; 8]; 6]; faces.len().div_ceil(8)];
        for (i, face) in faces.iter().cycle().take(planes.len() * 8).enumerate() {
            let [n, a] = [face.area.unit, face.at[0]].map(|v| v.to_array());
            for (k, v) in n.into_iter().chain(a).enumerate() {
                planes[i / 8][k][i % 8] = v;
            }
        }
        let ahead = vec![[0.0; 8]; planes.len()];
        Sides { numbers, faces, planes, first: 0, ahead }
    }

    /// How deep a point of the surface is inside the hull, along its normal. On
    /// a face, that is nothing for a point that looks the same way as the face
    /// or along it.
    fn depth(&mut self, sample: &Sample) -> f64 {
        let (p, along) = (sample.at, sample.normal);
        let count = self.planes.len();
        let mut nearest = f64::INFINITY;
        for step in 0..=count {
            let eight = (self.first / 8 + step) % count.max(1);
            let Some([nx, ny, nz, ax, ay, az]) = self.planes.get(eight) else { return 0.0 };
            let mut outside = [false; 8];
            let ahead = &mut self.ahead[eight];
            for i in 0..8 {
                let behind = (ax[i] - p.x) * nx[i] + (ay[i] - p.y) * ny[i] + (az[i] - p.z) * nz[i];
                let turned = along.x * nx[i] + along.y * ny[i] + along.z * nz[i];
                let on_it = (behind < LINE) & ((turned.abs() < ANGLE) | (turned > 1.0 - ANGLE));
                outside[i] = (behind <= -LINE) | on_it;
                ahead[i] = if turned > 0.0 { behind / turned } else { f64::INFINITY };
            }
            // The first eight are looked at from the first face on, and the ones
            // before it last.
            let from = if step == 0 { self.first % 8 } else { 0 };
            if let Some(i) = (from..8).find(|&i| outside[i]) {
                self.first = (eight * 8 + i) % self.faces.len();
                return 0.0;
            }
            nearest = ahead.iter().fold(nearest, |a, b| a.min(*b));
        }
        // It leaves through the nearest plane ahead, or next to it.
        let through = |face: &&Face| if face.volume(p).1 { None } else { face.leaves(p, along) };
        let near = self.ahead.as_flattened().iter().zip(&self.faces).filter(|(l, _)| **l <= nearest + LINE);
        let first = near.filter_map(|(_, face)| through(face)).reduce(f64::max);
        first.unwrap_or_else(|| self.faces.iter().filter_map(through).fold(0.0, f64::max))
    }
}

/// A point on the surface.
pub struct Sample {
    at: DVec3,
    normal: DVec3,
}

/// The points that say how far a hull is from the surface: a grid in every
/// triangle, from its middle along its first side.
pub struct Samples {
    /// By the cube of space they are in.
    cubes: FxHashMap<[i32; 3], Vec<Sample>>,
}

/// How large those cubes are.
const CUBE: f64 = 100.0;

fn cube(at: DVec3) -> [i32; 3] {
    (at / CUBE - 0.5).ceil().as_ivec3().to_array()
}

/// What this takes, in steps: a point that is tried, and one in a cube that a
/// hull reaches into.
const SAMPLE_STEPS: usize = 20;
const NEAR_STEPS: usize = 30;

impl Samples {
    pub fn of(points: &[DVec3], triangles: &[[u32; 3]], work: &Work) -> Result<Samples, Unsplit> {
        let mut cubes: FxHashMap<[i32; 3], Vec<Sample>> = FxHashMap::default();
        for t in triangles {
            let [a, b, c] = t.map(|i| points[i as usize]);
            let Area { unit: normal, narrow, .. } = Area::of([a, b, c]);
            let along = unit(b - a);
            let across = unit(normal.cross(along));
            let middle = (a + b + c) / 3.0;
            let reach = |axis: DVec3| [a, b, c].map(|p| (middle - p).dot(axis).abs()).into_iter().fold(0.0, f64::max);
            let [rows, columns] = [along, across].map(|axis| (reach(axis) / APART) as i64);
            work.spend((2 * rows as usize + 1) * (2 * columns as usize + 1) * SAMPLE_STEPS)?;
            for i in -rows..=rows {
                for j in -columns..=columns {
                    let at = middle + along * (i as f64 * APART) + across * (j as f64 * APART);
                    let [u, v, w] = [a - at, b - at, c - at];
                    let around = v.cross(w);
                    let within = around.dot(w.cross(u)) >= 0.0 && around.dot(u.cross(v)) >= 0.0;
                    if within && !(narrow && (i == 0 || j == 0)) {
                        cubes.entry(cube(at)).or_default().push(Sample { at, normal });
                    }
                }
            }
        }
        Ok(Samples { cubes })
    }

    /// How far the surface is inside the hull at the deepest point, or at the first
    /// one that is too deep.
    fn missing(&self, hull: &mut Hull, work: &Work) -> Result<f64, Unsplit> {
        let corners = || hull.corners.iter().map(|c| c.at);
        let lo = corners().fold(DVec3::INFINITY, DVec3::min) - 1.0;
        let hi = corners().fold(DVec3::NEG_INFINITY, DVec3::max) + 1.0;
        let (first, last) = (cube(lo), cube(hi));
        let mut sides = Sides::of(hull);
        let mut missing: f64 = 0.0;
        for x in first[0]..=last[0] {
            for y in first[1]..=last[1] {
                for z in first[2]..=last[2] {
                    let Some(samples) = self.cubes.get(&[x, y, z]) else { continue };
                    work.spend(samples.len() * NEAR_STEPS)?;
                    let near = samples.iter().filter(|s| s.at.cmpge(lo).all() && s.at.cmple(hi).all());
                    for sample in near {
                        missing = missing.max(sides.depth(sample));
                        if missing > LIMIT {
                            break;
                        }
                    }
                    if missing > LIMIT {
                        return Ok(missing);
                    }
                }
            }
        }
        // The corners and triangles of a piece are stored in this order, and which
        // plane faces share can depend on it.
        if let Some(&first) = sides.numbers.get(sides.first) {
            hull.faces.head = first;
        }
        Ok(missing)
    }
}

/// Adds another hull's corners to one, but for those it holds. Points on one
/// line add nothing.
pub fn add_corners(hull: &mut Hull, held: &mut FxHashSet<u32>, other: &Hull, points: &[DVec3]) {
    let corners: Vec<u32> = other.corners.numbers().collect();
    let line = |i: usize| {
        let at = [i, i + 1, i + 2].map(|k| other.corners[corners[k % corners.len()]].at);
        Area::of(at).narrow
    };
    if other.faces.len() == 0 && (0..corners.len()).all(line) {
        return;
    }
    for corner in corners {
        let name = other.corners[corner].name;
        if held.insert(name) {
            hull.add_point(points[name as usize], name);
        }
    }
}

/// Builds the hull of two or more pieces from their corners, and says what
/// merging them costs: how far it is from the surface. `two`: the pieces, or two
/// of them.
pub fn merge(mut hull: Hull, two: [&Hull; 2], points: &[DVec3], samples: &Samples, work: &Work) -> Result<(Hull, f64), Unsplit> {
    let mut again = 0;
    while !hull.build(work)? {
        if again > AGAIN {
            break;
        }
        // (Without the first corner from the second time on.)
        let names = hull.corners.iter().map(|c| c.name).skip(usize::from(again > 0));
        let mut new = Hull::default();
        for name in names {
            new.add_point(points[name as usize], name);
        }
        hull = new;
        again += 1;
    }
    let cost = if again > AGAIN {
        10.0 * LIMIT
    } else if hull.flat {
        // (Both sides count if the first face is narrow.)
        let first = hull.faces.iter().next().map(|f| f.area.normal).filter(|n| n.length() > AREA);
        let front = first.map_or(DVec3::ZERO, unit);
        let own = two[0].area(front) + two[1].area(front);
        (0.5 * (hull.area(front) - own)).max(0.0).sqrt()
    } else if hull.grew {
        samples.missing(&mut hull, work)?
    } else {
        0.0
    };
    Ok((hull, cost))
}

/// Merges the triangles of large meshes in groups of neighbours. A group whose
/// hull is too far from the surface stays as it was.
pub fn group(graph: &mut Graph, points: &[DVec3], samples: &Samples, work: &Work) -> Result<(), Unsplit> {
    if graph.left() <= MANY {
        return Ok(());
    }
    for halvings in 0..GROUPINGS {
        let most = graph.left() >> halvings;
        if most == 0 {
            break;
        }
        let mut taken = vec![false; graph.pieces.len()];
        let mut first = 0;
        for _ in 0..graph.left() / most {
            // Only triangles that nothing was merged with yet.
            let free = |graph: &Graph, taken: &[bool], i: usize| {
                let o = &graph.pieces[i];
                !o.gone && !taken[i] && !o.links.is_empty() && o.hull.corners.len() == 3
            };
            let Some(start) = (first..graph.pieces.len()).find(|&i| free(graph, &taken, i)) else { break };
            first = start;
            taken[start] = true;
            let mut members = vec![start as u32];
            let mut next = 0;
            while let Some(&member) = members.get(next) {
                next += 1;
                for &link in &graph.pieces[member as usize].links {
                    let other = graph.links[link as usize].other(member);
                    if members.len() < most && free(graph, &taken, other as usize) {
                        taken[other as usize] = true;
                        members.push(other);
                    }
                }
            }
            if members.len() < 3 {
                continue;
            }
            let (mut hull, mut held) = (Hull::default(), FxHashSet::default());
            for &member in &members {
                add_corners(&mut hull, &mut held, &graph.pieces[member as usize].hull, points);
            }
            let ends = graph.pieces[start].links.first().map_or([0; 2], |&link| graph.links[link as usize].ends);
            let two = ends.map(|end| &graph.pieces[end as usize].hull);
            let (hull, cost) = merge(hull, two, points, samples, work)?;
            if cost < LIMIT {
                for &other in &members[1..] {
                    graph.collapse(start as u32, other);
                }
                graph.pieces[start].hull = hull;
            }
        }
    }
    Ok(())
}
