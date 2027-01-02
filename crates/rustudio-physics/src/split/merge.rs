//! The order in which the solids of a mesh are merged for fewer pieces:
//! merges that keep the hull close to the mesh first, and of those the ones
//! that add the least.

use glam::Vec3;
use rapier3d::rayon::prelude::*;
use rustc_hash::FxHashSet;

use super::edges::{ConcaveEdges, Outline};
use super::grid::DistanceGrid;
use super::heap::Heap;
use super::hull::{compact, volume_and_area, Hull};
use super::solids::{root, Solids};
use super::{Unsplit, Work};

// With the numbers down to `Keep` the pieces match Studio 0.751's. Lengths are for
// a mesh 2 / 1.1 long.

/// How far outside the mesh a merged hull may reach, tried in turn.
const LIMITS: [f32; 13] = [1e-4, 0.001, 0.003, 0.005, 0.008, 0.012, 0.02, 0.05, 0.1, 0.2, 0.5, 1.0, f32::MAX];
/// How far past a concave edge one may reach, before those.
const EDGE_LIMITS: [f32; 5] = [1e-5, 1e-4, 0.001, 0.002, 0.005];
/// The merges at the first of these are for good: they are not worth a piece.
const FOR_GOOD: usize = 3;
/// The most corners the pieces have together, for each corner of the mesh and
/// for any mesh. With more, the first merges are for good too.
const CORNERS_PER_POINT: usize = 6;
const MOST_CORNERS: usize = 100_000;

/// What keeps two pieces apart.
#[derive(Clone, Copy)]
enum Keep<'a> {
    Distance(&'a DistanceGrid),
    Edges(&'a ConcaveEdges),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Merge {
    /// The solids whose pieces become one.
    pub pair: (u32, u32),
    /// The limit it kept to.
    pub limit: f32,
}

#[derive(Default)]
struct Set {
    corners: Vec<Vec3>,
    solids: u32,
    volume: f32,
    area: f32,
}

#[derive(Clone, Copy)]
struct Candidate {
    pair: (u32, u32),
    /// Solids in both when it was made: more now means it is out of date.
    solids: u32,
    cost: f32,
}

/// The sets of solids that are one piece by now.
struct Sets {
    list: Vec<Set>,
    parent: Vec<u32>,
}

/// Where hulls are made and tried, and the steps that took.
#[derive(Default)]
struct Bench {
    hull: Hull,
    points: Vec<Vec3>,
    triangles: Vec<[u32; 3]>,
    used: Vec<bool>,
    new: Vec<bool>,
    corners: Vec<Vec3>,
    outline: Outline,
    steps: usize,
}

impl Bench {
    /// Makes the hull of both sets.
    fn join(&mut self, sets: &Sets, (a, b): (usize, usize)) {
        self.points.clear();
        self.points.extend_from_slice(&sets.list[a].corners);
        self.points.extend_from_slice(&sets.list[b].corners);
        self.steps += self.points.len() * 400;
        self.hull.triangles(&self.points, &mut self.triangles);
    }

    /// What merging the sets just joined adds.
    fn cost(&self, sets: &Sets, (a, b): (usize, usize)) -> f32 {
        let (volume, area) = volume_and_area(&self.points, &self.triangles);
        let (a, b) = (&sets.list[a], &sets.list[b]);
        ((area - a.area) - b.area).max(((volume - a.volume) - b.volume) * 3.0)
    }

    /// Whether the hull just made, of `split` corners of one set and then
    /// those of the other, stays within `limit` of the mesh. Only its
    /// triangles between the two are new, and the corners it swallowed.
    fn fits_mesh(&mut self, split: u32, grid: &DistanceGrid, limit: f32) -> bool {
        self.used.clear();
        self.used.resize(self.points.len(), false);
        self.new.clear();
        self.new.resize(self.points.len(), false);
        let between = |t: &[u32; 3]| t.iter().any(|&i| i < split) && t.iter().any(|&i| i >= split);
        for t in &self.triangles {
            let between = between(t);
            for &i in t {
                self.used[i as usize] = true;
                self.new[i as usize] |= between;
            }
        }
        self.corners.clear();
        self.corners.extend(self.points.iter().zip(&self.new).filter(|(_, new)| **new).map(|(p, _)| *p));
        if self.corners.is_empty() {
            return true;
        }
        let at = |i: u32| self.points[i as usize];
        let steps = &mut self.steps;
        !self.triangles.iter().filter(|t| between(t)).any(|t| grid.leaves((at(t[0]) + at(t[1]) + at(t[2])) / 3.0, &self.corners, limit, steps))
            && !self.points.iter().zip(&self.used).any(|(&p, &used)| !used && grid.leaves(p, &self.corners, limit, steps))
    }

    fn fits(&mut self, sets: &Sets, (a, _): (usize, usize), keep: Keep, limit: f32) -> bool {
        match keep {
            Keep::Distance(grid) => self.fits_mesh(sets.list[a].corners.len() as u32, grid, limit),
            Keep::Edges(_) if self.hull.is_flat() => false,
            Keep::Edges(edges) => {
                self.outline.set(&self.points, &self.triangles);
                self.triangles.is_empty() || !edges.any_crossed(&self.outline, limit, &mut self.steps)
            }
        }
    }
}

impl Sets {
    fn of(&self, pair: (u32, u32)) -> (usize, usize) {
        let find = |mut i: u32| {
            while self.parent[i as usize] != i {
                i = self.parent[i as usize];
            }
            i as usize
        };
        (find(pair.0), find(pair.1))
    }

    /// Merges the sets just joined on `bench`.
    fn merge(&mut self, (a, b): (usize, usize), bench: &mut Bench) {
        compact(&mut bench.points, &mut bench.triangles);
        let gone = std::mem::take(&mut self.list[b]);
        let set = &mut self.list[a];
        set.corners.clear();
        set.corners.extend_from_slice(&bench.points);
        set.solids += gone.solids;
        set.volume += gone.volume;
        set.area += gone.area;
        self.parent[b] = a as u32;
    }

    fn outdated(&self, o: &Candidate) -> bool {
        let (a, b) = self.of(o.pair);
        a == b || o.solids != self.list[a].solids + self.list[b].solids
    }

    /// The pair of sets a link is between now, unless it is known.
    fn renewed(&self, o: &Candidate, known: &mut FxHashSet<(u32, u32, u32)>) -> Option<Candidate> {
        let (a, b) = self.of(o.pair);
        if a == b {
            return None;
        }
        let solids = self.list[a].solids + self.list[b].solids;
        let pair = (a.min(b) as u32, a.max(b) as u32);
        known.insert((pair.0, pair.1, solids)).then_some(Candidate { pair, solids, cost: 0.0 })
    }

    fn corners(&self) -> usize {
        self.list.iter().map(|s| s.corners.len()).sum()
    }
}

/// The corners of each piece's hull and the merges that make them one. `grid`
/// is only asked for when there is something to merge.
pub fn order(
    solids: Solids,
    edges: &ConcaveEdges,
    grid: impl FnOnce() -> Result<DistanceGrid, Unsplit>,
    work: &Work,
) -> Result<(Vec<Vec<Vec3>>, Vec<Merge>), Unsplit> {
    work.spend(solids.points.iter().map(|p| p.len() * 400).sum())?;
    let list = solids.points.par_iter().map_init(Bench::default, |bench, points| {
        let mut corners = points.clone();
        bench.hull.triangles(&corners, &mut bench.triangles);
        compact(&mut corners, &mut bench.triangles);
        let (volume, area) = volume_and_area(&corners, &bench.triangles);
        Set { corners, solids: 1, volume, area }
    });
    let mut sets = Sets { list: list.collect(), parent: (0..solids.points.len() as u32).collect() };
    // First the solids that a cut parted without need.
    let mut links = Links::default();
    for &(a, b) in &solids.touching {
        if !solids.hollow[a as usize] && !solids.hollow[b as usize] {
            links.add(&sets, a, b);
        }
    }
    sets.merge_all(&mut links, &EDGE_LIMITS[..FOR_GOOD], Keep::Edges(edges), None, work)?;
    let most = (CORNERS_PER_POINT * edges.points()).min(MOST_CORNERS);
    let mut out = Pieces { most, ..Pieces::default() };
    sets.merge_all(&mut links, &EDGE_LIMITS[FOR_GOOD..], Keep::Edges(edges), Some(&mut out), work)?;
    let mut links = all_links(&solids, &sets, work)?;
    if !links.list.is_empty() {
        sets.merge_all(&mut links, &LIMITS, Keep::Distance(&grid()?), Some(&mut out), work)?;
    }
    if out.number.is_empty() {
        out.take(&sets);
    }
    Ok((out.corners, out.merges))
}

/// The pieces at precision 1: those that are left once they have no more
/// corners together than allowed.
#[derive(Default)]
struct Pieces {
    most: usize,
    corners: Vec<Vec<Vec3>>,
    /// The number of the piece a set was, once they are taken.
    number: Vec<u32>,
    merges: Vec<Merge>,
}

impl Pieces {
    fn take(&mut self, sets: &Sets) {
        self.number = vec![0; sets.list.len()];
        for (i, set) in sets.list.iter().enumerate() {
            if sets.parent[i] == i as u32 {
                self.number[i] = self.corners.len() as u32;
                self.corners.push(set.corners.clone());
            }
        }
    }
}

/// Links between sets, each once for the solids that are in them.
#[derive(Default)]
struct Links {
    list: Vec<Candidate>,
    known: FxHashSet<(u32, u32, u32)>,
}

impl Links {
    fn add(&mut self, sets: &Sets, a: u32, b: u32) {
        let link = Candidate { pair: (a, b), solids: 0, cost: 0.0 };
        self.list.extend(sets.renewed(&link, &mut self.known));
    }
}

/// Everything that touches; what is still apart then goes by the cells: those
/// next to each other, and the solids within one.
fn all_links(solids: &Solids, sets: &Sets, work: &Work) -> Result<Links, Unsplit> {
    let mut links = Links::default();
    for &(a, b) in solids.touching.iter().chain(&solids.cornering) {
        links.add(sets, a, b);
    }
    let mut parts: Vec<u32> = (0..solids.points.len() as u32).collect();
    for l in &links.list {
        let (a, b) = (root(&mut parts, l.pair.0), root(&mut parts, l.pair.1));
        parts[b as usize] = a;
    }
    let mut apart = |a: u32, b: u32| root(&mut parts, a) != root(&mut parts, b);
    for (here, neighbours) in solids.in_cell.iter().zip(&solids.neighbours) {
        for &c in neighbours {
            let there = &solids.in_cell[c as usize];
            work.spend(here.len() * there.len() * 100)?;
            for &a in here {
                for &b in there {
                    if apart(a, b) {
                        links.add(sets, a, b);
                    }
                }
            }
        }
        work.spend(here.len() * here.len() * 50)?;
        for i in 0..here.len() {
            for j in 0..i {
                if apart(here[i], here[j]) {
                    links.add(sets, here[i], here[j]);
                }
            }
        }
    }
    Ok(links)
}

impl Sets {
    /// Merges what may be at each limit in turn, the cheapest first.
    fn merge_all(&mut self, links: &mut Links, limits: &[f32], keep: Keep, mut out: Option<&mut Pieces>, work: &Work) -> Result<(), Unsplit> {
        let known = &mut links.known;
        let mut waiting: Vec<Candidate> = std::mem::take(&mut links.list);
        waiting.retain(|o| {
            let (a, b) = self.of(o.pair);
            a != b
        });
        let mut corners = self.corners();
        if let Some(out) = out.as_deref_mut().filter(|out| out.number.is_empty() && corners <= out.most) {
            out.take(self);
        }
        let mut heap = Heap::default();
        let mut bench = Bench::default();
        let mut costed = 0;
        for &limit in limits {
            // The work is only known once it is done, so in parts.
            const PART: usize = 512;
            for (part, links) in waiting.chunks_mut(PART).enumerate() {
                let sets = &*self;
                let tried = links.par_iter_mut().enumerate().map_init(Bench::default, |bench, (i, o)| {
                    let pair = sets.of(o.pair);
                    bench.steps = 0;
                    bench.join(sets, pair);
                    if part * PART + i >= costed {
                        o.cost = bench.cost(sets, pair);
                    }
                    (bench.fits(sets, pair, keep, limit), bench.steps)
                });
                let tried: Vec<(bool, usize)> = tried.collect();
                work.spend(tried.iter().map(|t| t.1).sum())?;
                for (o, _) in links.iter().zip(&tried).filter(|(_, tried)| tried.0) {
                    heap.push(o.cost, *o);
                }
            }
            while let Some(o) = heap.pop() {
                let pair = self.of(o.pair);
                if pair.0 == pair.1 {
                    continue;
                }
                work.spend(std::mem::take(&mut bench.steps))?;
                if !self.outdated(&o) {
                    bench.join(self, pair);
                    let before = self.list[pair.0].corners.len() + self.list[pair.1].corners.len();
                    self.merge(pair, &mut bench);
                    corners = corners - before + self.list[pair.0].corners.len();
                    let Some(out) = out.as_deref_mut() else { continue };
                    if !out.number.is_empty() {
                        out.merges.push(Merge { pair: (out.number[pair.0], out.number[pair.1]), limit });
                    } else if corners <= out.most {
                        out.take(self);
                    }
                } else if let Some(mut o) = self.renewed(&o, known) {
                    let pair = self.of(o.pair);
                    bench.join(self, pair);
                    o.cost = bench.cost(self, pair);
                    if bench.fits(self, pair, keep, limit) {
                        heap.push(o.cost, o);
                    } else {
                        waiting.push(o);
                    }
                }
            }
            // Keep the links that still hold, renew the others.
            let mut kept = Vec::with_capacity(waiting.len());
            let mut renewed = Vec::new();
            for o in &waiting {
                if self.outdated(o) {
                    renewed.extend(self.renewed(o, known));
                } else {
                    kept.push(*o);
                }
            }
            costed = kept.len();
            kept.append(&mut renewed);
            waiting = kept;
        }
        links.list = waiting;
        Ok(())
    }
}
