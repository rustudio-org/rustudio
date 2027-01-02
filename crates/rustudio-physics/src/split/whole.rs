//! Derived from btConvexHullComputer.cpp of Bullet 2.82, Copyright (c) 2011 Ole
//! Kniemeyer, MAXON, www.maxon.net, zlib licence: see LICENSE-BULLET. This is an
//! altered version: rewritten in Rust, without its shrinking of the hull.
//!
//! The convex hull of points moved onto a grid of whole numbers, where nothing
//! is rounded: the points are halved, and the hulls of the halves are merged by
//! wrapping a band of triangles around both (Preparata and Hong 1977).

use std::cmp::Ordering::{self, Equal, Greater, Less};

use glam::Vec3;

use super::tunable::Piece;

const NONE: u32 = u32::MAX;
/// The grid's steps along each side of the points' box.
const STEPS: f32 = 10_216.0;

type Whole = [i64; 3];

fn sub(a: Whole, b: Whole) -> Whole {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn dot(a: Whole, b: Whole) -> i64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: Whole, b: Whole) -> Whole {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

/// A fraction, which can also be infinite or 0 / 0.
#[derive(Clone, Copy)]
struct Ratio {
    sign: i64,
    top: u64,
    bottom: u64,
}

impl Ratio {
    fn new(top: i64, bottom: i64) -> Ratio {
        let sign = top.signum() * if bottom < 0 { -1 } else { 1 };
        Ratio { sign, top: top.unsigned_abs(), bottom: bottom.unsigned_abs() }
    }

    fn is_lowest(self) -> bool {
        self.sign < 0 && self.bottom == 0
    }

    fn cmp(self, other: Ratio) -> Ordering {
        let size = || (u128::from(self.top) * u128::from(other.bottom)).cmp(&(u128::from(other.top) * u128::from(self.bottom)));
        match self.sign.cmp(&other.sign) {
            Equal if self.sign == 0 => Equal,
            Equal if self.sign < 0 => size().reverse(),
            Equal => size(),
            unequal => unequal,
        }
    }
}

struct Corner {
    at: Whole,
    /// The corners before and after it on the hull's outline seen along the
    /// last axis.
    outline: [u32; 2],
    edge: u32,
    /// Its place in the result.
    number: u32,
}

/// An edge from one corner. The edges of a corner are a ring.
#[derive(Clone, Copy)]
struct Edge {
    /// The ones before and after it in the ring.
    ring: [u32; 2],
    back: u32,
    to: u32,
    /// The merge it is from; they count down.
    age: i32,
}

/// The ends of a hull's outline: by the first axis and by the second (each time
/// the other one decides between equals).
#[derive(Clone, Copy)]
struct Outline {
    first: [u32; 2],
    second: [u32; 2],
}

struct Builder {
    corners: Vec<Corner>,
    edges: Vec<Edge>,
    free: Vec<u32>,
    age: i32,
}

/// Where the band grows on one of the two hulls.
#[derive(Clone, Copy)]
struct Rim {
    corner: u32,
    start: u32,
    /// Back along the edge taken last, and the first edge of the band.
    came: u32,
    first: u32,
    /// New edges not in the corner's ring yet, from the first to the last.
    head: u32,
    tail: u32,
}

impl Builder {
    fn at(&self, corner: u32) -> Whole {
        self.corners[corner as usize].at
    }

    fn edge(&self, edge: u32) -> Edge {
        self.edges[edge as usize]
    }

    fn end(&self, edge: u32) -> Whole {
        self.at(self.edge(edge).to)
    }

    /// Puts `b` after `a` in the ring (side 1), or before it (side 0).
    fn link(&mut self, side: usize, a: u32, b: u32) {
        self.edges[a as usize].ring[side] = b;
        self.edges[b as usize].ring[1 - side] = a;
    }

    fn add_edge(&mut self, from: u32, to: u32) -> u32 {
        let empty = Edge { ring: [NONE; 2], back: NONE, to: NONE, age: self.age };
        let [there, back] = [(); 2].map(|_| {
            self.free.pop().unwrap_or_else(|| {
                self.edges.push(empty);
                self.edges.len() as u32 - 1
            })
        });
        self.edges[there as usize] = Edge { back, to, ..empty };
        self.edges[back as usize] = Edge { back: there, to: from, ..empty };
        there
    }

    fn remove_edge(&mut self, edge: u32) {
        let back = self.edge(edge).back;
        for (edge, from) in [(edge, self.edge(back).to), (back, self.edge(edge).to)] {
            let [before, after] = self.edge(edge).ring;
            let left = if after == edge { NONE } else { after };
            if left != NONE {
                self.link(1, before, after);
            }
            self.corners[from as usize].edge = left;
        }
        self.free.extend([back, edge]);
    }

    /// The only edge between two corners that have no others.
    fn join(&mut self, a: u32, b: u32) {
        let edge = self.add_edge(a, b);
        for (corner, edge) in [(a, edge), (b, self.edge(edge).back)] {
            self.link(1, edge, edge);
            self.corners[corner as usize].edge = edge;
        }
    }

    fn alone(&mut self, corner: u32) -> Outline {
        self.corners[corner as usize].outline = [corner; 2];
        Outline { first: [corner; 2], second: [corner; 2] }
    }

    /// The hull of the corners from `start` to `end`, which are sorted.
    fn build(&mut self, start: u32, end: u32) -> Option<Outline> {
        let count = end - start;
        if count == 0 {
            return None;
        }
        // (Sorted: the second one is behind the first or in the same place.)
        let (a, b) = (start, start + 1);
        if count == 2 && self.at(a) != self.at(b) {
            let (p, q) = (self.at(a), self.at(b));
            let outline = if p[..2] == q[..2] {
                self.alone(a)
            } else {
                self.corners[a as usize].outline = [b; 2];
                self.corners[b as usize].outline = [a; 2];
                Outline { first: if p[0] <= q[0] { [a, b] } else { [b, a] }, second: [a, b] }
            };
            self.join(a, b);
            return Some(outline);
        }
        if count <= 2 {
            return Some(self.alone(start));
        }
        let half = start + count / 2;
        let last = self.at(half - 1);
        let after = (half..end).find(|&c| self.at(c) != last).unwrap_or(end);
        match (self.build(start, half), self.build(after, end)) {
            (Some(a), Some(b)) => Some(self.merge(a, b)),
            (a, b) => a.or(b),
        }
    }

    /// Joins the outlines, and gives the corners of the line that touches both
    /// from below; that is not an edge of the outline (false) when one hull is
    /// a point or an upright line above the other.
    fn merge_outlines(&mut self, a: &mut Outline, b: Outline) -> (bool, [u32; 2]) {
        let mut b = b;
        let flat = |s: &Self, c: u32| [s.at(c)[0], s.at(c)[1]];
        let (end, start) = (a.second[1], b.second[0]);
        if flat(self, end) == flat(self, start) {
            let [before, after] = self.corners[start as usize].outline;
            if before == start {
                let edge = self.corners[start as usize].edge;
                return (false, [end, if edge == NONE { start } else { self.edge(edge).to }]);
            }
            self.corners[before as usize].outline[1] = after;
            self.corners[after as usize].outline[0] = before;
            if start == b.first[0] {
                b.first[0] = if flat(self, after) < flat(self, before) { after } else { before };
            }
            if start == b.first[1] {
                b.first[1] = if flat(self, after) > flat(self, before) { after } else { before };
            }
        }
        // The two lines that touch both outlines: on the side of the highest
        // first coordinate, then of the lowest.
        let touching = [0, 1].map(|side| {
            let mut at = [a.first[1 - side], b.first[1 - side]];
            let sign = if side == 0 { 1 } else { -1 };
            let step = |s: &Self, corner: u32, forward: bool| s.corners[corner as usize].outline[usize::from(forward == (side == 1))];
            let gap = |s: &Self, p: u32, q: u32| {
                let (p, q) = (s.at(p), s.at(q));
                ((q[0] - p[0]) * sign, q[1] - p[1])
            };
            let (dx, _) = gap(self, at[0], at[1]);
            if dx == 0 {
                for (k, up) in [(0, -1), (1, 1)] {
                    let (first, mut height) = (at[k], self.at(at[k])[1]);
                    loop {
                        let next = step(self, at[k], k == 0);
                        let p = self.at(next);
                        if next == first || p[0] != self.at(first)[0] || (p[1] - height) * up < 0 {
                            break;
                        }
                        (at[k], height) = (next, p[1]);
                    }
                }
                return at;
            }
            let (near, up) = if dx > 0 { (0, -1) } else { (1, 1) };
            let far = 1 - near;
            loop {
                let (dx, dy) = gap(self, at[0], at[1]);
                let next = step(self, at[near], dx > 0);
                let (x, y) = gap(self, at[near], next);
                if next != at[near] && y * up >= 0 && (x == 0 || x < 0 && y * dx <= dy * x) {
                    at[near] = next;
                    continue;
                }
                let next = step(self, at[far], dx > 0);
                let (x, y) = gap(self, at[far], next);
                let (left, _) = if near == 0 { gap(self, at[0], next) } else { gap(self, next, at[1]) };
                if next != at[far] && left * -up > 0 && y * up > 0 && (x == 0 || x < 0 && y * dx < dy * x) {
                    at[far] = next;
                    continue;
                }
                return at;
            }
        });
        let [high, low] = touching;
        self.corners[low[0] as usize].outline[0] = low[1];
        self.corners[low[1] as usize].outline[1] = low[0];
        self.corners[high[0] as usize].outline[1] = high[1];
        self.corners[high[1] as usize].outline[0] = high[0];
        if self.at(b.first[0])[0] < self.at(a.first[0])[0] {
            a.first[0] = b.first[0];
        }
        if self.at(b.first[1])[0] >= self.at(a.first[1])[0] {
            a.first[1] = b.first[1];
        }
        a.second[1] = b.second[1];
        (true, high)
    }

    /// Whether `b` follows `a` in the ring of their corner. With no other edge
    /// in it, the way from `t` to `s` decides.
    fn follows(&self, a: u32, b: u32, s: Whole, t: Whole) -> Option<bool> {
        let [before, after] = self.edge(a).ring;
        if after == b && before == b {
            let from = self.end(self.edge(b).back);
            let turn = cross(sub(self.end(a), from), sub(self.end(b), from));
            return Some(dot(cross(t, s), turn) > 0);
        }
        (after == b || before == b).then_some(after == b)
    }

    /// The edge from `corner` of the hull on `side` that bends least from the
    /// last triangle of the band, and how much.
    fn least_bent(&self, side: usize, corner: u32, s: Whole, normal: Whole, across: Whole) -> (u32, Ratio) {
        let mut best = (NONE, Ratio::new(0, 0));
        let first = self.corners[corner as usize].edge;
        let mut edge = first;
        while edge != NONE {
            let Edge { ring, age, .. } = self.edge(edge);
            let t = sub(self.end(edge), self.at(corner));
            let (top, bottom) = (dot(t, across), dot(t, normal));
            if age > self.age && (top, bottom) != (0, 0) {
                let bend = Ratio::new(top, bottom);
                let better = match bend.cmp(best.1) {
                    _ if best.0 == NONE => true,
                    Equal => (side == 1) == (self.follows(best.0, edge, s, t) == Some(true)),
                    order => order == Less,
                };
                if better {
                    best = (edge, bend);
                }
            }
            edge = if ring[1] == first { NONE } else { ring[1] };
        }
        best
    }

    /// Both hulls have faces in the plane of the band's next triangle: moves
    /// the edges on to where the band leaves them.
    fn pass_flat_faces(&self, corners: [u32; 2], edges: [u32; 2]) -> [u32; 2] {
        let start = edges;
        let mut edges = edges;
        let from = corners.map(|c| self.at(c));
        let s = sub(from[1], from[0]);
        let known = if start[0] == NONE { start[1] } else { start[0] };
        let normal = cross(sub(self.end(known), from[0]), s);
        let height = dot(from[0], normal);
        let across = cross(s, normal);
        let mut ends = [0, 1].map(|k| if start[k] == NONE { from[k] } else { self.end(start[k]) });
        for k in 0..2 {
            let mut farthest = dot(ends[k], across);
            while edges[k] != NONE {
                let next = self.edge(self.edge(edges[k]).back).ring[k];
                let (end, reach) = (self.end(next), dot(self.end(next), across));
                if dot(end, normal) < height || self.edge(next).age == self.age || reach <= farthest {
                    break;
                }
                (farthest, edges[k], ends[k]) = (reach, next, end);
            }
        }
        let gap = |ends: [Whole; 2]| {
            let d = sub(ends[1], ends[0]);
            (dot(d, across), dot(d, s))
        };
        let (near, sign) = match gap(ends).0 {
            0 => return edges,
            1.. => (0, 1),
            _ => (1, -1),
        };
        let far = 1 - near;
        loop {
            let (dx, dy) = gap(ends);
            // Whether going on by `d` stays outside of the line between the ends.
            let passes = |d: Whole, level: bool| {
                let (x, y) = (dot(d, across), dot(d, s));
                let order = Ratio::new(y, x).cmp(Ratio::new(dy, dx));
                let steeper = if near == 0 { Greater } else { Less };
                if x == 0 { y * sign < 0 } else { x < 0 && (order == steeper || level && order == Equal) }
            };
            if edges[near] != NONE {
                let next = self.edge(self.edge(edges[near]).ring[far]).back;
                if self.edge(next).age > self.age && passes(sub(self.end(next), ends[near]), true) {
                    ends[near] = self.end(next);
                    edges[near] = if edges[near] == start[near] { NONE } else { next };
                    continue;
                }
            }
            if edges[far] != NONE {
                let next = self.edge(self.edge(edges[far]).back).ring[far];
                let d = sub(self.end(next), ends[far]);
                let mut moved = ends;
                moved[far] = self.end(next);
                if self.edge(next).age > self.age && dot(d, normal) == 0 && gap(moved).0 * sign > 0 && passes(d, false) {
                    (edges[far], ends) = (next, moved);
                    continue;
                }
            }
            return edges;
        }
    }

    /// The edge from `corner` in the plane of the outline's new edge `s` from
    /// which the band starts, if there is one.
    fn first_flat_edge(&self, side: usize, corner: u32, s: Whole, normal: Whole, across: Whole) -> u32 {
        let first = self.corners[corner as usize].edge;
        let (mut edge, mut start) = (first, NONE);
        while edge != NONE {
            let d = sub(self.end(edge), self.at(corner));
            if dot(d, normal) == 0 && dot(d, across) > 0 && (start == NONE || self.follows(start, edge, s, [0, 0, -1]) == Some(side == 1)) {
                start = edge;
            }
            let next = self.edge(edge).ring[1];
            edge = if next == first { NONE } else { next };
        }
        start
    }

    /// Removes the edges after `from` (side 1), or before it (side 0), up to `to`.
    fn remove_between(&mut self, side: usize, from: u32, to: u32) {
        let mut edge = self.edge(from).ring[side];
        while edge != to {
            let next = self.edge(edge).ring[side];
            self.remove_edge(edge);
            edge = next;
        }
    }

    fn merge(&mut self, mut a: Outline, b: Outline) -> Outline {
        self.age -= 1;
        let (beside, mut corners) = self.merge_outlines(&mut a, b);
        // A point that makes the triangle before the band's first one.
        let mut before;
        if beside {
            let s = sub(self.at(corners[1]), self.at(corners[0]));
            let normal = cross([0, 0, -1], s);
            let across = cross(s, normal);
            let flat = [0, 1].map(|side| self.first_flat_edge(side, corners[side], s, normal, across));
            if flat != [NONE; 2] {
                let last = self.pass_flat_faces(corners, flat);
                for (corner, edge) in corners.iter_mut().zip(last) {
                    if edge != NONE {
                        *corner = self.edge(edge).to;
                    }
                }
            }
            before = self.at(corners[1]);
            before[2] += 1;
        } else {
            before = self.at(corners[1]);
            before[0] += 1;
        }
        let mut rims = corners.map(|corner| Rim { corner, start: corner, came: NONE, first: NONE, head: NONE, tail: NONE });
        let mut started = false;
        loop {
            let corners = [rims[0].corner, rims[1].corner];
            let from = self.at(corners[0]);
            let s = sub(self.at(corners[1]), from);
            let normal = cross(sub(before, from), s);
            let across = cross(s, normal);
            let least = [0, 1].map(|side| self.least_bent(side, corners[side], s, normal, across));
            let order = match least {
                [(NONE, _), (NONE, _)] => {
                    self.join(corners[0], corners[1]);
                    return a;
                }
                [(NONE, _), _] => Greater,
                [_, (NONE, _)] => Less,
                [a, b] => a.1.cmp(b.1),
            };
            if !started || !least[usize::from(order != Less)].1.is_lowest() {
                let edge = self.add_edge(corners[0], corners[1]);
                for (side, edge) in [(0, edge), (1, self.edge(edge).back)] {
                    if rims[side].tail == NONE {
                        rims[side].head = edge;
                    } else {
                        self.link(side, rims[side].tail, edge);
                    }
                    rims[side].tail = edge;
                }
            }
            let least = [least[0].0, least[1].0];
            let next = if order == Equal { self.pass_flat_faces(corners, least) } else { least };
            for (side, not) in [(1, Less), (0, Greater)] {
                if order == not || next[side] == NONE {
                    continue;
                }
                let rim = &mut rims[side];
                if rim.came != NONE {
                    self.remove_between(side, rim.came, least[side]);
                }
                if rim.tail != NONE {
                    if rim.came == NONE {
                        rim.first = rim.head;
                        self.link(side, self.edge(least[side]).ring[1 - side], rim.head);
                    } else {
                        self.link(side, rim.came, rim.head);
                    }
                    self.link(side, rim.tail, least[side]);
                    (rim.head, rim.tail) = (NONE, NONE);
                } else if rim.came == NONE {
                    rim.first = least[side];
                }
                before = self.at(rim.corner);
                let Edge { to, back, .. } = self.edge(next[side]);
                (rim.corner, rim.came) = (to, back);
            }
            if rims.iter().all(|r| r.corner == r.start) {
                break;
            }
            started = true;
        }
        for (side, rim) in rims.into_iter().enumerate() {
            if rim.came == NONE {
                self.link(side, rim.tail, rim.head);
                self.corners[rim.corner as usize].edge = rim.tail;
                continue;
            }
            self.remove_between(side, rim.came, rim.first);
            if rim.tail != NONE {
                self.link(side, rim.came, rim.head);
                self.link(side, rim.tail, rim.first);
            }
        }
        a
    }
}

/// The hull of `points`, whose corners are up to a step of the grid away from
/// them. Flat ones have both sides; without a triangle there is none.
pub fn hull(points: &[Vec3]) -> Option<Piece> {
    let (lo, hi) = points.iter().fold((Vec3::INFINITY, Vec3::NEG_INFINITY), |(lo, hi), p| (lo.min(*p), hi.max(*p)));
    let size = hi - lo;
    let longest = if size.x < size.y { if size.y < size.z { 2 } else { 1 } } else if size.x < size.z { 2 } else { 0 };
    let shortest = if size.x < size.y { if size.x < size.z { 0 } else { 2 } } else if size.y < size.z { 1 } else { 2 };
    let shortest = if shortest == longest { (longest + 1) % 3 } else { shortest };
    let middle = 3 - longest - shortest;
    // (Mirrored when the axes change their order, so that outside stays outside.)
    let step = size * (1.0 / STEPS) * if (middle + 1) % 3 == longest { 1.0 } else { -1.0 };
    let per_step = Vec3::from_array(step.to_array().map(|s| if s == 0.0 { 0.0 } else { 1.0 / s }));
    let centre = (lo + hi) * 0.5;
    // (All are within half the steps, unless the box is too large or too small
    // to divide by.)
    let whole = |v: f32| v.clamp(-STEPS, STEPS) as i64;
    let mut at: Vec<Whole> = points.iter().map(|p| (*p - centre) * per_step).map(|p| [middle, longest, shortest].map(|k| whole(p[k]))).collect();
    at.sort_unstable_by_key(|p| [p[1], p[0], p[2]]);
    at.dedup();

    let corners: Vec<Corner> = at.iter().map(|&at| Corner { at, outline: [NONE; 2], edge: NONE, number: NONE }).collect();
    let mut hull = Builder { edges: Vec::new(), free: Vec::new(), age: 0, corners };
    let outline = hull.build(0, hull.corners.len() as u32)?;
    // The corners in the order they are reached from the first one.
    let mut order = vec![outline.first[0]];
    hull.corners[order[0] as usize].number = 0;
    let mut piece = Piece { points: Vec::new(), triangles: Vec::new() };
    let mut k = 0;
    while let Some(&corner) = order.get(k) {
        k += 1;
        let Corner { at, edge: first, .. } = hull.corners[corner as usize];
        let mut p = Vec3::ZERO;
        for (axis, at) in [middle, longest, shortest].into_iter().zip(at) {
            p[axis] = at as f32;
        }
        piece.points.push(p * step + centre);
        let mut edge = first;
        while edge != NONE {
            let Edge { ring, to, .. } = hull.edge(edge);
            let number = &mut hull.corners[to as usize].number;
            if *number == NONE {
                *number = order.len() as u32;
                order.push(to);
            }
            edge = if ring[1] == first { NONE } else { ring[1] };
        }
    }
    // Each face as a fan from the first of its corners.
    const DONE: i32 = i32::MAX;
    for (number, &corner) in order.iter().enumerate() {
        let first = hull.corners[corner as usize].edge;
        let mut edge = first;
        while edge != NONE {
            let (mut side, mut last) = (edge, NONE);
            while hull.edge(side).age != DONE {
                hull.edges[side as usize].age = DONE;
                let to = hull.corners[hull.edge(side).to as usize].number;
                if last != NONE && to != number as u32 {
                    piece.triangles.push([number as u32, last, to]);
                }
                last = to;
                side = hull.edge(hull.edge(side).back).ring[0];
            }
            let next = hull.edge(edge).ring[1];
            edge = if next == first { NONE } else { next };
        }
    }
    (!piece.triangles.is_empty()).then_some(piece)
}
