//! The concave edges of a mesh, to tell whether a hull reaches past one into
//! the open.

use glam::Vec3;

use super::hull::normal_of;
use super::solids::{unit, Edges};

struct Edge {
    from: Vec3,
    to: Vec3,
    way: Vec3,
    /// The surfaces on both sides (normal and offset) and the directions in
    /// them away from the edge. None where the surface ends or has no area.
    sides: Option<[Side; 2]>,
    /// How sharply it folds: 0 is flat, 1 is all the way back.
    fold: f32,
}

struct Side {
    normal: Vec3,
    offset: f32,
    away: Vec3,
}

struct Node {
    low: Vec3,
    high: Vec3,
    /// Edges `first..first + count`, or children `first` and `first + 1`.
    first: u32,
    count: u32,
}

pub struct ConcaveEdges {
    edges: Vec<Edge>,
    nodes: Vec<Node>,
    points: usize,
}

/// A hull to test, with what the tests of its edges share.
#[derive(Default)]
pub struct Outline {
    planes: Vec<(Vec3, f32)>,
    edges: Vec<(Vec3, Vec3)>,
    low: Vec3,
    high: Vec3,
}

impl Outline {
    pub fn set(&mut self, points: &[Vec3], triangles: &[[u32; 3]]) {
        let at = |i: u32| points[i as usize];
        self.planes.clear();
        self.edges.clear();
        (self.low, self.high) = (Vec3::INFINITY, Vec3::NEG_INFINITY);
        for t in triangles {
            let n = unit(normal_of(at(t[0]), at(t[1]), at(t[2])));
            if n != Vec3::ZERO {
                self.planes.push((n, -n.dot(at(t[0]))));
            }
            for (a, b) in [(t[0], t[1]), (t[1], t[2]), (t[2], t[0])] {
                self.low = self.low.min(at(a));
                self.high = self.high.max(at(a));
                if a < b {
                    self.edges.push((at(a), at(b)));
                }
            }
        }
    }

    /// Whether the edge passes through the hull shrunk by `inset`, for more
    /// than its first or last `end`.
    fn meets(&self, e: &Edge, inset: f32, end: f32) -> bool {
        let (mut enter, mut leave) = (f32::MIN, f32::MAX);
        for (n, offset) in &self.planes {
            let h = n.dot(e.from) + offset + inset;
            let slope = n.dot(e.way);
            if slope != 0.0 {
                let t = -h / slope;
                if slope > 0.0 {
                    leave = leave.min(t);
                } else {
                    enter = enter.max(t);
                }
                if leave < enter {
                    return false;
                }
            } else if h > 0.0 {
                return false;
            }
        }
        let rest = (e.to - e.from).length() - enter;
        // Only around one of its ends doesn't count.
        let (at_start, at_end) = (leave < end, rest < end);
        leave > 0.0 && rest > 0.0 && at_start == at_end
    }
}

impl Edge {
    /// Whether the hull reaches more than `limit` into the open at this edge.
    fn crossed(&self, hull: &Outline, limit: f32) -> bool {
        let Some(sides) = &self.sides else { return hull.meets(self, limit, limit) };
        if !hull.meets(self, -1e-5, limit) {
            return false;
        }
        let line = self.to - self.from;
        // How far in front of both sides it gets, and how far along each.
        let mut front = f32::MIN;
        let mut along = [0.0f32; 2];
        for &(a, b) in &hull.edges {
            let height = |p: Vec3| [0, 1].map(|k| sides[k].normal.dot(p) + sides[k].offset);
            let (ha, hb) = (height(a), height(b));
            front = front.max(ha[0].min(ha[1])).max(hb[0].min(hb[1]));
            let (da, db) = (ha[0] - ha[1], hb[0] - hb[1]);
            if da * db < 0.0 {
                let t = da / (da - db);
                front = front.max((hb[0] * t + ha[0] * (1.0 - t)).min(hb[1] * t + ha[1] * (1.0 - t)));
            }
            for k in 0..2 {
                if ha[k] * hb[k] < 0.0 {
                    let p = a + (b - a) * (ha[k] / (ha[k] - hb[k])) - self.from;
                    if sides[k].away.dot(p) > 0.0 {
                        let across = p - line * (line.dot(p) / line.length_squared());
                        along[k] = along[k].max(across.length_squared());
                    }
                }
            }
        }
        along[0].min(along[1]).sqrt() * self.fold + (1.0 - self.fold) * front > limit
    }
}

impl ConcaveEdges {
    pub fn new(mesh: &Edges) -> ConcaveEdges {
        let mut edges: Vec<Edge> = mesh
            .dividing(0.001)
            .into_iter()
            .map(|(e, _)| {
                let e = e as usize;
                let (from, to) = mesh.ends(e);
                let line = to - from;
                let area = |n: Vec3| (n.length_squared() >= 1e-12).then_some(n);
                let normals = area(mesh.normal(e / 3)).zip(mesh.twin(e).and_then(|twin| area(mesh.normal(twin / 3))));
                let sides = normals.map(|(n, m)| {
                    let side = |normal: Vec3, away: Vec3| Side { normal, offset: -normal.dot(from), away };
                    let (n, m) = (n / n.length(), m / m.length());
                    [side(n, n.cross(line)), side(m, line.cross(m))]
                });
                let fold = sides.as_ref().map_or(0.0, |[a, b]| (1.0 - a.normal.dot(b.normal).clamp(-1.0, 1.0)) * 0.5);
                Edge { from, to, way: unit(line), sides, fold }
            })
            .collect();
        let mut nodes = vec![Node { low: Vec3::ZERO, high: Vec3::ZERO, first: 0, count: 0 }];
        let mut open = vec![(0, 0, edges.len())];
        while let Some((node, from, to)) = open.pop() {
            let (mut low, mut high) = (Vec3::INFINITY, Vec3::NEG_INFINITY);
            for e in &edges[from..to] {
                low = low.min(e.from).min(e.to);
                high = high.max(e.from).max(e.to);
            }
            if to - from <= 4 {
                nodes[node] = Node { low, high, first: from as u32, count: (to - from) as u32 };
                continue;
            }
            nodes[node] = Node { low, high, first: nodes.len() as u32, count: 0 };
            let axis = (high - low).max_position();
            let half = (to - from) / 2;
            edges[from..to].select_nth_unstable_by(half, |a, b| (a.from[axis] + a.to[axis]).total_cmp(&(b.from[axis] + b.to[axis])));
            for range in [(from, from + half), (from + half, to)] {
                open.push((nodes.len(), range.0, range.1));
                nodes.push(Node { low, high, first: 0, count: 0 });
            }
        }
        ConcaveEdges { edges, nodes, points: mesh.points() }
    }

    /// How many corners the mesh has.
    pub fn points(&self) -> usize {
        self.points
    }

    /// Whether the hull reaches more than `limit` past a concave edge.
    /// Adds its steps to `steps`.
    pub fn any_crossed(&self, hull: &Outline, limit: f32, steps: &mut usize) -> bool {
        if self.edges.is_empty() {
            return false;
        }
        let apart = |low: Vec3, high: Vec3| low.cmpgt(hull.high).any() || high.cmplt(hull.low).any();
        let mut open = [0u32; 64];
        let mut n = 1;
        while n > 0 {
            n -= 1;
            let node = &self.nodes[open[n] as usize];
            if apart(node.low, node.high) {
                continue;
            }
            if node.count == 0 {
                (open[n], open[n + 1]) = (node.first, node.first + 1);
                n += 2;
                continue;
            }
            for e in &self.edges[node.first as usize..(node.first + node.count) as usize] {
                if !apart(e.from.min(e.to), e.from.max(e.to)) {
                    *steps += hull.edges.len() * 4;
                    if e.crossed(hull, limit) {
                        return true;
                    }
                }
            }
        }
        false
    }
}
