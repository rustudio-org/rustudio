//! Convex solids that fill a concave mesh: space is divided along the mesh's
//! concave edges, the surface is cut by the cells, and in each cell the pieces
//! of surface that face each other bound one solid.
//!
//! With these constants the pieces match Studio 0.751's.

use glam::Vec3;
use rapier3d::rayon::prelude::*;
use rustc_hash::FxHashMap;

use super::cells::{Cells, Plane};
use super::hull::normal_of;
use super::winding::{half_angle, Winding};
use super::{Mesh, Unsplit, Work};

/// How concave an edge has to be to divide space: the sine of its bend.
const LEAST_BEND: f32 = 0.05;
/// The smallest sphere along such an edge, with the mesh 2 / 1.1 long.
const LEAST_RADIUS: f32 = 0.01;
const TINY: f32 = 1e-7;
const NONE: u32 = u32::MAX;

pub struct Solids {
    /// The surface and the inner corners of each.
    pub points: Vec<Vec<Vec3>>,
    /// Solids whose surfaces meet where a cell cut them.
    pub touching: Vec<(u32, u32)>,
    /// Solids with a corner of the cells in common.
    pub cornering: Vec<(u32, u32)>,
    /// Solids bounded by surfaces that don't hang together.
    pub hollow: Vec<bool>,
    /// The solids in each cell, once for each piece of surface.
    pub in_cell: Vec<Vec<u32>>,
    pub neighbours: Vec<Vec<u32>>,
}

fn next(e: usize) -> usize {
    if e % 3 == 2 { e - 2 } else { e + 1 }
}

pub fn unit(v: Vec3) -> Vec3 {
    let l = v.length_squared();
    if l > 1e-14 { v * (1.0 / l.sqrt()) } else { Vec3::ZERO }
}

/// `v` as a unit vector, or one across the edge when it has no length.
fn unit_or_across(v: Vec3, edge: Vec3) -> Vec3 {
    if v.length_squared() > 1e-14 {
        unit(v)
    } else if edge.y.abs() <= TINY && edge.z.abs() <= TINY {
        unit(Vec3::new(-edge.z, 0.0, edge.x))
    } else {
        unit(Vec3::new(0.0, edge.z, -edge.y))
    }
}

pub struct Edges<'a> {
    mesh: &'a Mesh,
    /// The edge the other way, for each corner's edge to the next corner.
    twin: Vec<u32>,
}

impl Edges<'_> {
    pub fn new(mesh: &Mesh) -> Edges<'_> {
        let corners = mesh.triangles.as_flattened();
        // (The last of several edges the same way.)
        let last: FxHashMap<(u32, u32), u32> = (0..corners.len()).map(|e| ((corners[e], corners[next(e)]), e as u32)).collect();
        let twin = (0..corners.len()).map(|e| last.get(&(corners[next(e)], corners[e])).copied().unwrap_or(NONE)).collect();
        Edges { mesh, twin }
    }

    fn point(&self, e: usize) -> Vec3 {
        self.mesh.points[self.mesh.triangles.as_flattened()[e] as usize]
    }

    pub fn points(&self) -> usize {
        self.mesh.points.len()
    }

    pub fn ends(&self, e: usize) -> (Vec3, Vec3) {
        (self.point(e), self.point(next(e)))
    }

    pub fn twin(&self, e: usize) -> Option<usize> {
        (self.twin[e] != NONE).then_some(self.twin[e] as usize)
    }

    /// The normal of triangle `t`, as long as twice its area.
    pub fn normal(&self, t: usize) -> Vec3 {
        normal_of(self.point(3 * t), self.point(3 * t + 1), self.point(3 * t + 2))
    }

    /// The edges to divide space along, each with the normal of the plane that
    /// halves it: concave ones, and those where the surface ends or folds.
    pub fn dividing(&self, least_bend: f32) -> Vec<(u32, Vec3)> {
        let mut out = Vec::new();
        for e in 0..self.twin.len() {
            let (a, b, c) = (self.point(e), self.point(next(e)), self.point(next(next(e))));
            let edge = b - a;
            let twin = self.twin[e];
            let mut ends = twin == NONE || self.twin[twin as usize] != e as u32;
            let n = normal_of(a, b, c);
            if n.length_squared() <= 1e-14 {
                // A triangle without area counts at its longest side.
                let (ab, bc, ca) = (edge.length_squared(), (c - b).length_squared(), (a - c).length_squared());
                let longest = ab > 1e-14 && ab >= bc - TINY && ab >= ca - TINY;
                // (Of two that long the second.)
                if !longest || (ab - bc).abs() <= TINY {
                    continue;
                }
                ends = true;
            }
            let n = unit(n);
            if ends {
                out.push((e as u32, unit_or_across(n.cross(edge), edge)));
            } else if e as u32 <= twin {
                let m = unit(normal_of(a, self.point(next(next(twin as usize))), b));
                let bend = -n.cross(m).dot(unit(edge));
                if bend > least_bend || (bend.abs() < TINY && n.dot(m) < 0.0) {
                    out.push((e as u32, unit_or_across(m - n, edge)));
                }
            }
        }
        out
    }
}

/// Points of the box from -1 to 1 by tenths.
struct Tenths {
    cells: FxHashMap<[i32; 3], Vec<u32>>,
    points: Vec<Vec3>,
}

impl Tenths {
    fn new(points: Vec<Vec3>) -> Tenths {
        let mut t = Tenths { cells: FxHashMap::default(), points: Vec::new() };
        points.into_iter().for_each(|p| t.push(p));
        t
    }

    fn push(&mut self, p: Vec3) {
        self.cells.entry((p * 10.0).floor().as_ivec3().to_array()).or_default().push(self.points.len() as u32);
        self.points.push(p);
    }

    /// Calls `visit` with the points of the cells within `reach` of `p`.
    fn near(&self, p: Vec3, reach: f32, mut visit: impl FnMut(u32, Vec3)) {
        let (lo, hi) = (((p - reach) * 10.0).floor().as_ivec3(), ((p + reach) * 10.0).floor().as_ivec3());
        for x in lo.x..=hi.x {
            for y in lo.y..=hi.y {
                for z in lo.z..=hi.z {
                    for &i in self.cells.get(&[x, y, z]).into_iter().flatten() {
                        visit(i, self.points[i as usize]);
                    }
                }
            }
        }
    }
}

struct Piece {
    edge: u32,
    from: f32,
    to: f32,
    normal: Vec3,
}

/// Spheres over the dividing edges, none of them around an end of another:
/// edges are halved until that holds or they get too small.
fn spheres(edges: &Edges, work: &Work) -> Result<Vec<(Vec3, f32)>, Unsplit> {
    let dividing = edges.dividing(LEAST_BEND);
    let ends = |e: u32| edges.ends(e as usize);
    let sphere = |e: u32, from: f32, to: f32| {
        let (a, b) = ends(e);
        let t = (to + from) * 0.5;
        (b * t + a * (1.0 - t), (b - a).length() * ((to - from) * 0.5))
    };
    let mut corners: Vec<u32> = dividing.iter().flat_map(|d| [d.0 as usize, next(d.0 as usize)]).map(|e| edges.mesh.triangles.as_flattened()[e]).collect();
    corners.sort_unstable();
    corners.dedup();
    let mut points: Vec<Vec3> = corners.iter().map(|&i| edges.mesh.points[i as usize]).collect();
    let mut pieces: Vec<Option<Piece>> = dividing.iter().map(|&(edge, normal)| Some(Piece { edge, from: 0.0, to: 1.0, normal })).collect();
    let mut inside = Vec::new();
    for _ in 0..79 {
        if points.is_empty() {
            break;
        }
        // Only the ends made in the last round are new to anyone.
        let tested = Tenths::new(std::mem::take(&mut points));
        for i in 0..pieces.len() {
            let Some(&Piece { edge, from, to, normal }) = pieces[i].as_ref() else { continue };
            let (c, r) = sphere(edge, from, to);
            inside.clear();
            let mut seen = 0;
            tested.near(c, r, |_, p| {
                seen += 1;
                if p.distance_squared(c) < r * r - 1e-14 {
                    inside.push(p);
                }
            });
            work.spend(100 + seen * 4 + inside.len() * 400)?;
            if inside.is_empty() {
                continue;
            }
            pieces[i] = None;
            let mut open = vec![(from, to)];
            while let Some((a, b)) = open.pop() {
                let (c, r) = sphere(edge, a, b);
                if r * 0.5 >= LEAST_RADIUS && inside.iter().any(|p| p.distance(c) < r - TINY) {
                    let middle = (a + b) * 0.5;
                    open.extend([(a, middle), (middle, b)]);
                    continue;
                }
                if a > from + TINY {
                    let (p, q) = ends(edge);
                    points.push(q * a + p * (1.0 - a));
                }
                pieces.push(Some(Piece { edge, from: a, to: b, normal }));
            }
        }
        pieces.retain(Option::is_some);
    }
    // Of spheres in one place the largest.
    let mut out: Vec<(Vec3, f32, Vec3)> = Vec::new();
    let mut centres = Tenths::new(Vec::new());
    for p in pieces.into_iter().flatten() {
        let (c, r) = sphere(p.edge, p.from, p.to);
        let mut same = NONE;
        centres.near(c, TINY, |i, q| {
            if same == NONE && (q - c).abs().max_element() <= TINY {
                same = i;
            }
        });
        if same == NONE {
            centres.push(c);
            out.push((c, r, p.normal));
        } else if r > out[same as usize].1 {
            out[same as usize] = (c, r, p.normal);
        }
    }
    // Each becomes two, one on either side of the plane that halves the edge.
    let aside = LEAST_RADIUS * 0.2;
    let near = out.iter().map(|&(c, r, n)| (c - n * aside, r));
    let far = out.iter().map(|&(c, r, n)| (c + n * aside, r));
    Ok(near.chain(far).collect())
}

#[derive(Clone, Copy)]
struct Corner {
    at: Vec3,
    next: u32,
    /// Of the edge from here: the plane that made it and the mesh's edge.
    plane: u32,
    edge: u32,
}

/// A triangle being cut by the planes of a cell, one after the other
/// (Sutherland and Hodgman, 1974).
struct Polygon {
    corners: Vec<Corner>,
    first: u32,
}

impl Polygon {
    /// Cuts off what is beyond plane `k`. Whether something is left. A
    /// triangle in the plane stays if it faces out of the cell.
    fn cut(&mut self, normal: Vec3, plane: &Plane, k: u32) -> bool {
        let hair = plane.normal.length_squared() * 1e-12;
        let height = |p: Vec3| plane.height(p);
        let (mut leaves, mut enters, mut t_out, mut t_in) = (NONE, NONE, 0.0, 0.0);
        let (mut within, mut on) = (false, false);
        let mut i = self.first;
        let mut h = height(self.corners[i as usize].at);
        loop {
            let s = h.abs() * h;
            if s < -hair {
                within = true;
            } else if s < hair {
                on = true;
            }
            let j = self.corners[i as usize].next;
            let g = height(self.corners[j as usize].at);
            let r = g.abs() * g;
            if s <= hair && r > hair {
                (leaves, t_out) = (i, h.abs() / (h.abs() + g.abs()));
            } else if s > hair && r <= hair {
                (enters, t_in) = (i, h.abs() / (h.abs() + g.abs()));
            } else if s.abs() <= hair && r.abs() <= hair && self.corners[i as usize].plane == NONE {
                self.corners[i as usize].plane = k;
            }
            (i, h) = (j, g);
            if i == self.first {
                break;
            }
        }
        if !within && !on {
            return false;
        }
        if on {
            // It may lie in the plane: then it belongs to one of the two cells.
            let facing = plane.normal.dot(normal);
            let facing = facing.abs() * facing;
            let parallel = plane.normal.length_squared() * normal.length_squared() * 0.999998;
            if facing >= parallel {
                return true;
            }
            if !within || facing < -parallel {
                return false;
            }
        }
        if leaves != NONE && enters != NONE {
            let between = |c: &[Corner], i: u32, t: f32| {
                let from = c[i as usize];
                from.at * (1.0 - t) + c[from.next as usize].at * t
            };
            let made = self.corners.len() as u32;
            let at = between(&self.corners, leaves, t_out);
            self.corners[enters as usize].at = between(&self.corners, enters, t_in);
            self.corners.push(Corner { at, next: enters, plane: k, edge: NONE });
            self.corners[leaves as usize].next = made;
            self.first = made;
        }
        true
    }
}

/// Connected surface in one cell.
struct Patch {
    cell: u32,
    triangles: Vec<[Vec3; 3]>,
}

/// The surface cut into patches, by cell, and which patches touch.
fn patches(edges: &Edges, cells: &Cells, work: &Work) -> Result<(Vec<Patch>, Vec<(u32, u32)>), Unsplit> {
    const EMPTY: u32 = u32::MAX;
    let mut patches: Vec<Patch> = Vec::new();
    let mut touching = Vec::new();
    // The patch of a triangle in a cell.
    let mut patch_of: FxHashMap<(u32, u32), u32> = FxHashMap::default();
    let mut placed = vec![false; edges.mesh.triangles.len()];
    let mut open: Vec<(u32, u32)> = Vec::new();
    let mut inner: Vec<u32> = Vec::new();
    let mut polygon = Polygon { corners: Vec::with_capacity(16), first: 0 };
    let start = (0..cells.planes.len()).find(|&c| !cells.corners_of[c].is_empty()).ok_or(Unsplit::NoSurface)? as u32;
    let cell_of = |t: usize| {
        let middle = [0, 1, 2].map(|k| edges.point(3 * t + k));
        let middle = (middle[0] + middle[1] + middle[2]) / 3.0;
        let mut c = start;
        for _ in 0..cells.planes.len() {
            work.spend(cells.planes[c as usize].len() * 4)?;
            match cells.planes[c as usize].iter().position(|p| p.height(middle) > 1e-6) {
                Some(k) => c = cells.neighbours[c as usize][k],
                None => break,
            }
        }
        Ok(c)
    };
    for t in 0..placed.len() {
        if !placed[t] {
            open.push((cell_of(t)?, t as u32));
        }
        while let Some((cell, seed)) = open.pop() {
            if patch_of.contains_key(&(cell, seed)) || cells.corners_of[cell as usize].is_empty() {
                continue;
            }
            let id = patches.len() as u32;
            let mut triangles = Vec::new();
            inner.push(seed);
            while let Some(t) = inner.pop() {
                if patch_of.contains_key(&(cell, t)) {
                    continue;
                }
                work.spend(1000 + cells.planes[cell as usize].len() * 20)?;
                let e = 3 * t as usize;
                let p = [edges.point(e), edges.point(e + 1), edges.point(e + 2)];
                let normal = normal_of(p[0], p[1], p[2]);
                polygon.corners.clear();
                polygon.corners.extend((0..3).map(|k| Corner { at: p[k], next: (k as u32 + 1) % 3, plane: NONE, edge: (e + k) as u32 }));
                polygon.first = 0;
                let cut_away = cells.planes[cell as usize].iter().enumerate().position(|(k, plane)| !polygon.cut(normal, plane, k as u32));
                if let Some(k) = cut_away {
                    patch_of.insert((cell, t), EMPTY);
                    let beyond = (cells.neighbours[cell as usize][k], t);
                    if !patch_of.contains_key(&beyond) {
                        open.push(beyond);
                    }
                    continue;
                }
                patch_of.insert((cell, t), id);
                let mut i = polygon.first;
                loop {
                    let c = polygon.corners[i as usize];
                    let other = if c.edge == NONE { t } else { edges.twin[c.edge as usize] / 3 };
                    if c.edge == NONE || edges.twin[c.edge as usize] != NONE {
                        if c.plane == NONE {
                            if !patch_of.contains_key(&(cell, other)) {
                                inner.push(other);
                            }
                        } else {
                            let beyond = (cells.neighbours[cell as usize][c.plane as usize], other);
                            match patch_of.get(&beyond) {
                                None => open.push(beyond),
                                Some(&EMPTY) => {}
                                Some(&patch) => touching.push((id, patch)),
                            }
                        }
                    }
                    i = c.next;
                    if i == polygon.first {
                        break;
                    }
                }
                let at = |i: u32| polygon.corners[i as usize];
                let mut b = at(polygon.first).next;
                while at(b).next != polygon.first {
                    let c = at(b).next;
                    triangles.push([at(polygon.first).at, at(b).at, at(c).at]);
                    b = c;
                }
                placed[t as usize] = true;
            }
            if !triangles.is_empty() {
                patches.push(Patch { cell, triangles });
            }
        }
    }
    // By cell, in the order they were found.
    let mut order: Vec<u32> = (0..patches.len() as u32).collect();
    order.sort_by_key(|&i| patches[i as usize].cell);
    let mut place = vec![0; patches.len()];
    for (new, &old) in order.iter().enumerate() {
        place[old as usize] = new as u32;
    }
    patches.sort_by_key(|p| p.cell);
    let touching = touching.into_iter().filter_map(|(a, b)| Some((*place.get(a as usize)?, *place.get(b as usize)?))).collect();
    Ok((patches, touching))
}

/// Whether `p` is on the solid side of a patch.
fn behind(patch: &Patch, p: Vec3) -> bool {
    patch.triangles.iter().map(|t| half_angle(t, p)).sum::<f32>() >= 0.0
}

/// The solids of one cell, as its patches (numbered from 0) and corners.
fn solids_of(patches: &[Patch], corners: &[(u32, Vec3)]) -> Vec<(Vec<usize>, Vec<u32>)> {
    let n = patches.len();
    let mut below = vec![false; n * n];
    for i in 0..n {
        for j in 0..n {
            below[i * n + j] = i != j && patches[i].triangles.as_flattened().iter().all(|&p| behind(&patches[j], p));
        }
    }
    let below = |i: usize, j: usize| below[i * n + j];
    // A corner goes to the nearest patch, if it is behind that.
    let owner: Vec<Option<usize>> = corners
        .iter()
        .map(|&(_, p)| {
            let mut best = (None, f32::MAX);
            for (i, patch) in patches.iter().enumerate() {
                let d = patch.triangles.iter().map(|t| super::grid::distance_squared(p, t)).fold(f32::MAX, f32::min).sqrt();
                if d < best.1 {
                    best = (behind(patch, p).then_some(i), d);
                }
            }
            best.0
        })
        .collect();
    let mut used = vec![false; n];
    let mut out = Vec::new();
    for i in 0..n {
        if used[i] {
            continue;
        }
        let mut group = vec![i];
        for j in 0..n {
            // Patches that face each other with none in between.
            if j != i
                && !used[j]
                && group.iter().all(|&g| below(j, g) && below(g, j))
                && (0..n).all(|k| k == i || !(below(i, k) && below(k, j)) || below(j, k))
            {
                group.push(j);
            }
        }
        for &g in &group {
            used[g] = true;
        }
        let own = corners.iter().zip(&owner).filter(|(_, o)| o.is_some_and(|o| group.contains(&o))).map(|(c, _)| c.0).collect();
        out.push((group, own));
    }
    out
}

impl Solids {
    pub fn new(edges: &Edges, winding: &Winding, work: &Work) -> Result<Solids, Unsplit> {
        let mut spheres = spheres(edges, work)?;
        if spheres.is_empty() {
            spheres.push((Vec3::ZERO, 1.0));
        }
        let cells = Cells::new(&spheres, work)?;
        let (patches, touching) = patches(edges, &cells, work)?;
        work.spend(cells.corners.len() * winding.steps())?;
        let inside: Vec<bool> = cells.corners.par_iter().map(|&c| winding.around(c) > 0.5).collect();

        let mut points = Vec::new();
        let mut solid_of = vec![NONE; patches.len()];
        let mut first_patch = vec![patches.len(); cells.planes.len() + 1];
        for (i, p) in patches.iter().enumerate().rev() {
            first_patch[p.cell as usize] = i;
        }
        for c in (0..cells.planes.len()).rev() {
            first_patch[c] = first_patch[c].min(first_patch[c + 1]);
        }
        let mut at_corner: Vec<(u32, u32)> = Vec::new();
        for c in 0..cells.planes.len() {
            let (from, to) = (first_patch[c], first_patch[c + 1]);
            if from == to {
                continue;
            }
            let corners: Vec<(u32, Vec3)> = cells.corners_of[c].iter().filter(|&&i| inside[i as usize]).map(|&i| (i, cells.corners[i as usize])).collect();
            // (Every corner of each against every triangle of the others.)
            let triangles: usize = patches[from..to].iter().map(|p| p.triangles.len()).sum();
            work.spend((triangles * 3 + corners.len()).saturating_mul(triangles).saturating_mul(if to - from > 1 { 40 } else { 1 }))?;
            for (group, own) in solids_of(&patches[from..to], &corners) {
                let id = points.len() as u32;
                let mut all: Vec<Vec3> = Vec::new();
                for g in group {
                    solid_of[from + g] = id;
                    all.extend(patches[from + g].triangles.as_flattened());
                }
                all.extend(own.iter().map(|&i| cells.corners[i as usize]));
                // Of equal corners the last found counts.
                all.reverse();
                at_corner.extend(own.iter().map(|&i| (i, id)));
                points.push(all);
            }
        }
        at_corner.sort_unstable();

        // Surface that hangs together, over the cuts.
        let mut surface: Vec<u32> = (0..patches.len() as u32).collect();
        for &(a, b) in &touching {
            let (a, b) = (root(&mut surface, a), root(&mut surface, b));
            surface[b as usize] = a;
        }
        let mut surface_of = vec![NONE; points.len()];
        let mut hollow = vec![false; points.len()];
        for (p, &s) in solid_of.iter().enumerate() {
            let own = root(&mut surface, p as u32);
            let known = &mut surface_of[s as usize];
            hollow[s as usize] |= *known != NONE && *known != own;
            *known = own;
        }
        let touching = touching.into_iter().map(|(a, b)| (solid_of[a as usize], solid_of[b as usize])).filter(|(a, b)| a != b).collect();
        let mut cornering = Vec::new();
        for shared in at_corner.chunk_by(|a, b| a.0 == b.0) {
            work.spend(shared.len() * shared.len() * 10)?;
            for j in 0..shared.len() {
                cornering.extend((0..j).map(|k| (shared[j].1, shared[k].1)).filter(|(a, b)| a != b));
            }
        }
        let in_cell = first_patch.windows(2).map(|w| solid_of[w[0]..w[1]].to_vec()).collect();
        if points.is_empty() {
            return Err(Unsplit::NoSurface);
        }
        Ok(Solids { points, touching, cornering, hollow, in_cell, neighbours: cells.neighbours })
    }
}

/// The number `i`'s set goes by.
pub fn root(sets: &mut [u32], mut i: u32) -> u32 {
    while sets[i as usize] != i {
        sets[i as usize] = sets[sets[i as usize] as usize];
        i = sets[i as usize];
    }
    i
}
