//! Derived from HACD by Khaled Mamou (hacdHACD.cpp, hacdGraph.cpp), Copyright
//! (c) 2011 Khaled Mamou, BSD-3-Clause: see LICENSE-HACD. Rewritten in Rust.
//!
//! Hierarchical Approximate Convex Decomposition (Mamou and Ghorbel, "A simple
//! and efficient approach for 3D mesh approximate convex decomposition", 2009):
//! every triangle is a piece at first, and the two neighbours whose common hull
//! is nearest to the surface become one until none is near enough.
//!
//! What is different here than in HACD is in precise.rs.

use std::cmp::{Ordering, Reverse};
use std::collections::{BTreeSet, BinaryHeap};

use glam::{DVec3, Vec3};
use rapier3d::rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};

use super::hacd_hull::Hull;
use super::precise::{add_corners, group, merge, same_points, Area, Samples};
use super::tunable::Piece;
use super::{Unsplit, Work};

/// Meshes are made twice this large from corner to corner of their box.
pub const SIZE: f64 = 1000.0;
/// How far a hull may be from the surface.
pub const LIMIT: f64 = 10.0;
/// Of links that cost the same the first comes first.
const LATER: f64 = 1e-10;

/// What it takes, in steps, to see whether two triangles are neighbours.
const PAIR_STEPS: usize = 5;

pub struct Part {
    pub hull: Hull,
    pub links: BTreeSet<u32>,
    pub gone: bool,
}

/// Two neighbours.
pub struct Link {
    pub ends: [u32; 2],
    pub cost: f64,
    gone: bool,
}

impl Link {
    pub fn other(&self, end: u32) -> u32 {
        self.ends[usize::from(self.ends[0] == end)]
    }
}

pub struct Graph {
    pub pieces: Vec<Part>,
    pub links: Vec<Link>,
    left: usize,
}

impl Graph {
    /// Triangles are neighbours over an edge. Three on one edge are not all of
    /// each other, and neither are two with more than one edge in common.
    fn of(points: &[DVec3], triangles: &[[u32; 3]], work: &Work) -> Result<Graph, Unsplit> {
        let hull = |t: &[u32; 3]| {
            let mut hull = Hull::default();
            for &i in t {
                hull.add_point(points[i as usize], i);
            }
            hull
        };
        let pieces = triangles.iter().map(|t| Part { hull: hull(t), links: BTreeSet::new(), gone: false }).collect();
        let mut graph = Graph { pieces, links: Vec::new(), left: triangles.len() };

        let same = same_points(points);
        let corners: Vec<[u32; 3]> = triangles.iter().map(|t| t.map(|i| same[i as usize])).collect();
        let mut around = vec![Vec::new(); points.len()];
        for (i, t) in triangles.iter().enumerate() {
            if !Area::of(t.map(|i| points[i as usize])).narrow {
                for corner in corners[i] {
                    if around[corner as usize].last() != Some(&(i as u32)) {
                        around[corner as usize].push(i as u32);
                    }
                }
            }
        }
        let edges = |t: u32| {
            let [a, b, c] = corners[t as usize];
            [(a, b), (b, c), (c, a)].map(|(a, b)| (a.min(b), a.max(b)))
        };
        let mut joined: FxHashSet<(u32, u32)> = FxHashSet::default();
        for around in &around {
            work.spend(around.len() * around.len() * PAIR_STEPS)?;
            for (k, &a) in around.iter().enumerate() {
                for &b in &around[k + 1..] {
                    let others = edges(b);
                    let common = edges(a).into_iter().filter(|e| others.contains(e) && joined.insert(*e)).count();
                    if common == 1 {
                        graph.link(a, b);
                    }
                }
            }
        }
        Ok(graph)
    }

    fn link(&mut self, a: u32, b: u32) {
        let name = self.links.len() as u32;
        self.links.push(Link { ends: [a, b], cost: 0.0, gone: false });
        self.pieces[a as usize].links.insert(name);
        self.pieces[b as usize].links.insert(name);
    }

    /// How many pieces there are.
    pub fn left(&self) -> usize {
        self.left
    }

    fn between(&self, a: u32, b: u32) -> Option<u32> {
        let (few, end) = if self.pieces[a as usize].links.len() < self.pieces[b as usize].links.len() { (a, b) } else { (b, a) };
        self.pieces[few as usize].links.iter().copied().find(|&l| self.links[l as usize].other(few) == end)
    }

    /// The second piece's neighbours become the first's.
    pub fn collapse(&mut self, a: u32, b: u32) {
        let Some(between) = self.between(a, b) else { return };
        self.links[between as usize].gone = true;
        self.pieces[a as usize].links.remove(&between);
        self.pieces[b as usize].links.remove(&between);
        for link in std::mem::take(&mut self.pieces[b as usize].links) {
            let other = self.links[link as usize].other(b);
            if self.between(a, other).is_some() {
                self.links[link as usize].gone = true;
                self.pieces[other as usize].links.remove(&link);
            } else {
                self.links[link as usize].ends = [a, other];
                self.pieces[a as usize].links.insert(link);
            }
        }
        self.pieces[b as usize].gone = true;
        self.pieces[b as usize].hull = Hull::default();
        self.left -= 1;
    }

    /// The hull of a link's two pieces, and what merging them costs.
    fn merged(&self, ends: [u32; 2], points: &[DVec3], samples: &Samples, work: &Work) -> Result<(Hull, f64), Unsplit> {
        let two = ends.map(|end| &self.pieces[end as usize].hull);
        let mut hull = two[0].clone();
        let mut held = hull.corners.iter().map(|c| c.name).collect();
        add_corners(&mut hull, &mut held, two[1], points);
        merge(hull, two, points, samples, work)
    }

    /// The larger hull is the one the other's corners are added to.
    fn order(&self, link: u32) -> [u32; 2] {
        let [a, b] = self.links[link as usize].ends;
        let corners = |i: u32| self.pieces[i as usize].hull.corners.len();
        if corners(b) > corners(a) { [b, a] } else { [a, b] }
    }

    /// Looks at links again, and puts them on the list.
    fn weigh(&mut self, links: &[u32], next: &mut BinaryHeap<Reverse<Next>>, points: &[DVec3], samples: &Samples, work: &Work) -> Result<(), Unsplit> {
        let weigh = |&link: &u32| {
            let ends = self.order(link);
            Ok((ends, self.merged(ends, points, samples, work)?.1))
        };
        let weighed: Vec<_> = links.par_iter().map(weigh).collect::<Result<_, _>>()?;
        for (&name, (ends, cost)) in links.iter().zip(weighed) {
            let link = &mut self.links[name as usize];
            link.ends = ends;
            link.cost = cost.max(link.cost);
            next.push(Reverse(Next { key: link.cost + f64::from(name) * LATER, link: name, cost: link.cost }));
        }
        Ok(())
    }

    fn simplify(&mut self, points: &[DVec3], samples: &Samples, work: &Work) -> Result<(), Unsplit> {
        let mut next = BinaryHeap::new();
        let all: Vec<u32> = (0..self.links.len() as u32).filter(|&l| !self.links[l as usize].gone).collect();
        self.weigh(&all, &mut next, points, samples, work)?;
        while let Some(Reverse(Next { link, cost, .. })) = next.pop() {
            let o = &self.links[link as usize];
            if o.gone || o.cost != cost {
                continue;
            }
            if cost >= LIMIT {
                break;
            }
            let [a, b] = o.ends;
            self.pieces[a as usize].hull = self.merged([a, b], points, samples, work)?.0;
            self.collapse(a, b);
            let near = |l: &u32| self.links[*l as usize].cost <= LIMIT;
            let links: Vec<u32> = self.pieces[a as usize].links.iter().copied().filter(near).collect();
            self.weigh(&links, &mut next, points, samples, work)?;
        }
        Ok(())
    }
}

struct Next {
    key: f64,
    link: u32,
    /// What it cost when it was put on the list.
    cost: f64,
}

impl Ord for Next {
    fn cmp(&self, other: &Next) -> Ordering {
        self.key.total_cmp(&other.key).then(self.link.cmp(&other.link))
    }
}

impl PartialOrd for Next {
    fn partial_cmp(&self, other: &Next) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for Next {
    fn eq(&self, other: &Next) -> bool {
        self.cmp(other).is_eq()
    }
}

impl Eq for Next {}

/// The pieces of a mesh; `soup`: its triangles, three points each, all finite.
pub fn split(soup: &[Vec3], work: &Work) -> Result<Vec<Piece>, Unsplit> {
    let mut numbers: FxHashMap<[u32; 3], u32> = FxHashMap::default();
    let mut corners = Vec::new();
    let mut number = |p: Vec3| {
        *numbers.entry(p.to_array().map(|c| (c + 0.0).to_bits())).or_insert_with(|| {
            corners.push(p);
            corners.len() as u32 - 1
        })
    };
    let triangles: Vec<[u32; 3]> = soup.as_chunks::<3>().0.iter().map(|t| t.map(&mut number)).collect();
    let own: Vec<DVec3> = corners.iter().map(|p| p.as_dvec3()).collect();
    let (lo, hi) = own.iter().fold((DVec3::INFINITY, DVec3::NEG_INFINITY), |(lo, hi), p| (lo.min(*p), hi.max(*p)));
    let size = (hi - lo).length();
    if !(size > 0.0) {
        return Err(Unsplit::NoSurface);
    }
    let middle = own.iter().sum::<DVec3>() / own.len() as f64;
    let points: Vec<DVec3> = own.iter().map(|p| (*p - middle) * (2.0 * SIZE / size)).collect();

    let samples = Samples::of(&points, &triangles, work)?;
    let mut graph = Graph::of(&points, &triangles, work)?;
    group(&mut graph, &points, &samples, work)?;
    graph.simplify(&points, &samples, work)?;

    let mut pieces = Vec::new();
    for part in graph.pieces.into_iter().filter(|p| !p.gone) {
        let mut hull = part.hull;
        // A triangle that nothing was merged with is a piece if it is large
        // enough as it came.
        if hull.faces.len() == 0 {
            let names: Vec<u32> = hull.corners.numbers().collect();
            for i in names {
                hull.corners[i].at = own[hull.corners[i].name as usize];
            }
            hull.build(work)?;
        }
        if hull.faces.len() == 0 {
            continue;
        }
        let numbers: Vec<u32> = hull.corners.numbers().collect();
        let place = |corner: u32| numbers.iter().position(|&n| n == corner).unwrap_or(0) as u32;
        pieces.push(Piece {
            points: numbers.iter().map(|&n| corners[hull.corners[n].name as usize]).collect(),
            triangles: hull.faces.iter().map(|f| f.corners.map(place)).collect(),
        });
    }
    if pieces.is_empty() { Err(Unsplit::NoSurface) } else { Ok(pieces) }
}
