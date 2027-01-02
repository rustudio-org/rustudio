//! Convex hulls of a few to a few thousand points: Quickhull (Barber, Dobkin
//! and Huhdanpaa, 1996).
//!
//! Points closer to the hull than a hundred-thousandth of the set's size don't
//! become corners of it, so that the pieces match Studio 0.751's. Which of several equal
//! points is a corner hangs on the rounding, so this counts in `f32`.

use glam::Vec3;

const TOLERANCE: f32 = 1e-5;
const NONE: u32 = u32::MAX;

struct Face {
    v: [u32; 3],
    /// The face over the edge from `v[i]` to `v[i + 1]`.
    next_to: [u32; 3],
    normal: Vec3,
    /// Points outside this face: a list through `Hull::next`.
    outside: u32,
    farthest: u32,
    distance: f32,
    alive: bool,
}

/// Makes hulls; keeps its memory from one to the next.
#[derive(Default)]
pub struct Hull {
    faces: Vec<Face>,
    next: Vec<u32>,
    gone: Vec<u32>,
    /// The edges around the faces taken away: start, end and the face beyond.
    rim: Vec<(u32, u32, u32)>,
    /// The rim edge from each corner.
    rim_at: Vec<u32>,
    inside: Vec3,
    flat: bool,
    /// How far behind a face a point still counts as in front of it.
    behind: f32,
}

fn normal(a: Vec3, b: Vec3, c: Vec3) -> Vec3 {
    let n = (b - a).cross(c - a);
    let length = n.length();
    if length < 1e-8 { Vec3::ZERO } else { n * (1.0 / length) }
}

impl Hull {
    /// Makes hulls without corners that lie within an edge or a face.
    pub fn clean() -> Hull {
        Hull { behind: TOLERANCE, ..Hull::default() }
    }

    /// The outward triangles of the hull of `points`, as indices into it. A
    /// flat set has the same triangles on both sides; a line or a point none.
    pub fn triangles(&mut self, points: &[Vec3], out: &mut Vec<[u32; 3]>) {
        out.clear();
        self.faces.clear();
        self.flat = false;
        if points.len() < 3 {
            return;
        }
        let at = |i: u32| points[i as usize];
        let (mut low, mut high) = ([0u32; 3], [0u32; 3]);
        for (i, p) in points.iter().enumerate() {
            for k in 0..3 {
                if p[k] < at(low[k])[k] {
                    low[k] = i as u32;
                }
                if p[k] > at(high[k])[k] {
                    high[k] = i as u32;
                }
            }
        }
        let size = Vec3::from_array(std::array::from_fn(|k| at(high[k])[k] - at(low[k])[k]));
        let eps = (size.length() * TOLERANCE).max(TOLERANCE);
        let axis = if size.x > size.y {
            if size.x > size.z { 0 } else { 2 }
        } else if size.y > size.z {
            1
        } else {
            2
        };
        if size[axis] < TOLERANCE {
            return;
        }
        let (a, b) = (low[axis], high[axis]);
        // The point farthest from a plane through a and `skip`.
        let farthest = |normal: Vec3, skip: &[u32]| {
            let mut best = (NONE, TOLERANCE, false);
            for (i, p) in points.iter().enumerate() {
                let d = (*p - at(a)).dot(normal);
                if d.abs() > best.1 && !skip.contains(&(i as u32)) {
                    best = (i as u32, d.abs(), d > 0.0);
                }
            }
            (best.0, best.2)
        };
        let d = at(b) - at(a);
        let across = if d.x > TOLERANCE || d.y > TOLERANCE { Vec3::new(d.y, -d.x, 0.0) } else { Vec3::new(d.z, 0.0, -d.x) };
        let across = across * (1.0 / across.length());
        let (c, _) = farthest(across, &[a, b]);
        if c == NONE {
            self.flat = true;
            self.outline(points, across, [a, b], eps, out);
            return;
        }
        let upright = normal(at(a), at(b), at(c));
        let (d, front) = farthest(upright, &[a, b, c]);
        if d == NONE {
            self.flat = true;
            self.outline(points, upright, [a, b], eps, out);
            return;
        }
        let (a, b) = if front { (b, a) } else { (a, b) };
        self.inside = (at(a) + at(b) + at(c) + at(d)) * 0.25;
        for (v, next_to) in [([a, b, c], [2, 3, 1]), ([a, c, d], [0, 3, 2]), ([a, d, b], [1, 3, 0]), ([b, d, c], [2, 1, 0])] {
            self.add(points, v, next_to);
        }
        self.next.clear();
        self.next.resize(points.len(), NONE);
        for i in 0..points.len() as u32 {
            if ![a, b, c, d].contains(&i) {
                self.give(points, i, 0, eps);
            }
        }
        let mut f = 0;
        while f < self.faces.len() {
            while self.faces[f].alive && self.faces[f].farthest != NONE && self.faces[f].distance >= eps {
                self.raise(points, f as u32, eps);
            }
            f += 1;
        }
        out.extend(self.faces.iter().filter(|f| f.alive).map(|f| f.v));
    }

    /// Whether the last points were all in one plane.
    pub fn is_flat(&self) -> bool {
        self.flat
    }

    fn add(&mut self, points: &[Vec3], v: [u32; 3], next_to: [u32; 3]) {
        let [a, b, c] = v.map(|i| points[i as usize]);
        self.faces.push(Face { v, next_to, normal: normal(a, b, c), outside: NONE, farthest: NONE, distance: f32::MIN, alive: true });
    }

    fn above(&self, points: &[Vec3], f: u32, p: Vec3) -> f32 {
        let face = &self.faces[f as usize];
        (p - points[face.v[0] as usize]).dot(face.normal)
    }

    /// Hands point `i` to the first face from `from` on which it is well
    /// outside of, or else to the one it is farthest outside of.
    fn give(&mut self, points: &[Vec3], i: u32, from: usize, eps: f32) {
        let p = points[i as usize];
        let mut best = (NONE, 0.0);
        for f in from as u32..self.faces.len() as u32 {
            let d = self.above(points, f, p);
            if d > best.1 {
                best = (f, d);
                if d > eps {
                    break;
                }
            }
        }
        if best.0 != NONE {
            self.put(best.0, i, best.1);
        }
    }

    fn put(&mut self, f: u32, i: u32, distance: f32) {
        let face = &mut self.faces[f as usize];
        self.next[i as usize] = face.outside;
        face.outside = i;
        if distance > face.distance {
            (face.farthest, face.distance) = (i, distance);
        }
    }

    /// Adds the farthest point outside `start` to the hull.
    fn raise(&mut self, points: &[Vec3], start: u32, eps: f32) {
        let top = self.faces[start as usize].farthest;
        let p = points[top as usize];
        // The faces it sees or lies in, and those that would turn inside out.
        self.gone.clear();
        self.gone.push(start);
        self.faces[start as usize].alive = false;
        let mut n = 0;
        while n < self.gone.len() {
            let Face { v, next_to, .. } = self.faces[self.gone[n] as usize];
            for k in 0..3 {
                let f = next_to[k];
                if !self.faces[f as usize].alive {
                    continue;
                }
                let (a, b) = (points[v[k] as usize], points[v[(k + 1) % 3] as usize]);
                if self.above(points, f, p) >= -self.behind || normal(a, b, p).dot(self.inside - a) > TOLERANCE {
                    self.faces[f as usize].alive = false;
                    self.gone.push(f);
                }
            }
            n += 1;
        }
        self.rim_at.resize(points.len(), NONE);
        if !self.trace() {
            self.keep_largest();
            if !self.trace() {
                // Rounding got in the way: the point stays out.
                for &f in &self.gone {
                    self.faces[f as usize].alive = true;
                }
                self.drop_point(points, start, top);
                return;
            }
        }
        // A new face on each edge of the rim, in order around it.
        let base = self.faces.len() as u32;
        let count = self.rim.len() as u32;
        let mut edge = self.rim[count as usize - 1];
        for i in 0..count {
            let (from, to, beyond) = edge;
            edge = self.rim[self.rim_at[to as usize] as usize];
            self.add(points, [from, to, top], [beyond, base + (i + 1) % count, base + (i + count - 1) % count]);
            let far = &mut self.faces[beyond as usize];
            let k = (0..3).find(|&k| far.v[k] == to).expect("faces share an edge");
            far.next_to[k] = base + i;
        }
        for &(from, ..) in &self.rim {
            self.rim_at[from as usize] = NONE;
        }
        for g in 0..self.gone.len() {
            let mut i = std::mem::replace(&mut self.faces[self.gone[g] as usize].outside, NONE);
            while i != NONE {
                let next = self.next[i as usize];
                if i != top {
                    self.give(points, i, base as usize, eps);
                }
                i = next;
            }
        }
    }

    /// Finds the edges around the faces that are gone. False, with `rim_at`
    /// cleared, when they are not one loop.
    fn trace(&mut self) -> bool {
        self.rim.clear();
        let mut sound = true;
        for &g in &self.gone {
            let face = &self.faces[g as usize];
            for k in 0..3 {
                if self.faces[face.next_to[k] as usize].alive {
                    let from = face.v[k];
                    sound &= self.rim_at[from as usize] == NONE;
                    self.rim_at[from as usize] = self.rim.len() as u32;
                    self.rim.push((from, face.v[(k + 1) % 3], face.next_to[k]));
                }
            }
        }
        if sound && self.rim.len() >= 3 {
            let mut at = 0;
            let mut n = 0;
            while n < self.rim.len() && at != NONE && (n == 0 || at != 0) {
                at = self.rim_at[self.rim[at as usize].1 as usize];
                n += 1;
            }
            sound = at == 0 && n == self.rim.len();
        } else {
            sound = false;
        }
        if !sound {
            for &(from, ..) in &self.rim {
                self.rim_at[from as usize] = NONE;
            }
        }
        sound
    }

    /// Takes away all faces but the largest group that hangs together.
    fn keep_largest(&mut self) {
        let mut group = vec![NONE; self.faces.len()];
        let mut largest = (0, NONE);
        for f in 0..self.faces.len() {
            if !self.faces[f].alive || group[f] != NONE {
                continue;
            }
            group[f] = f as u32;
            let (mut open, mut n) = (vec![f as u32], 0);
            while let Some(g) = open.pop() {
                n += 1;
                for next in self.faces[g as usize].next_to {
                    if self.faces[next as usize].alive && group[next as usize] == NONE {
                        group[next as usize] = f as u32;
                        open.push(next);
                    }
                }
            }
            if n > largest.0 {
                largest = (n, f as u32);
            }
        }
        for (f, face) in self.faces.iter_mut().enumerate() {
            if face.alive && group[f] != largest.1 {
                face.alive = false;
                self.gone.push(f as u32);
            }
        }
    }

    /// Takes point `gone` out of the points outside face `f`.
    fn drop_point(&mut self, points: &[Vec3], f: u32, gone: u32) {
        let face = &mut self.faces[f as usize];
        let mut i = std::mem::replace(&mut face.outside, NONE);
        (face.farthest, face.distance) = (NONE, f32::MIN);
        while i != NONE {
            let next = self.next[i as usize];
            if i != gone {
                let d = self.above(points, f, points[i as usize]);
                self.put(f, i, d);
            }
            i = next;
        }
    }

    /// Both sides of a flat set.
    fn outline(&mut self, points: &[Vec3], normal: Vec3, start: [u32; 2], eps: f32, out: &mut Vec<[u32; 3]>) {
        // The outline, by adding the point farthest outside each edge.
        let mut ring: Vec<u32> = start.to_vec();
        let mut i = 0;
        while i < ring.len() {
            let (a, b) = (ring[i], ring[(i + 1) % ring.len()]);
            let from = points[a as usize];
            let side = (points[b as usize] - from).cross(normal).normalize_or_zero();
            let mut best = (NONE, eps);
            for (k, p) in points.iter().enumerate() {
                let d = (*p - from).dot(side);
                if d > best.1 {
                    best = (k as u32, d);
                }
            }
            if best.0 == NONE || ring.contains(&best.0) {
                i += 1;
            } else {
                ring.insert(i + 1, best.0);
            }
        }
        // (Each side from another corner: no two triangles share all of an
        // edge's sides, so the two sides close into one surface.)
        let n = ring.len();
        for k in 1..n - 1 {
            out.push([ring[0], ring[k], ring[k + 1]]);
            out.push([ring[(k + 2) % n], ring[k + 1], ring[1]]);
        }
    }
}

/// The normal of a triangle, as long as twice its area, from its shorter sides.
pub fn normal_of(a: Vec3, b: Vec3, c: Vec3) -> Vec3 {
    let (ab, bc, ca) = (b - a, c - b, a - c);
    let (x, y, z) = (ab.length_squared(), bc.length_squared(), ca.length_squared());
    if x > y && x > z {
        bc.cross(ca)
    } else if y <= z {
        ab.cross(bc)
    } else {
        ca.cross(ab)
    }
}

/// Volume and surface of closed triangles.
pub fn volume_and_area(points: &[Vec3], triangles: &[[u32; 3]]) -> (f32, f32) {
    let (mut volume, mut area) = (0.0f32, 0.0f32);
    for t in triangles {
        let [a, b, c] = t.map(|i| points[i as usize]);
        volume += a.dot(b.cross(c));
        area += normal_of(a, b, c).length();
    }
    (volume * (1.0 / 6.0), area * 0.5)
}

/// Keeps only the points `triangles` use, in their order.
pub fn compact(points: &mut Vec<Vec3>, triangles: &mut [[u32; 3]]) {
    let mut to = vec![NONE; points.len()];
    for i in triangles.iter().flatten() {
        to[*i as usize] = 0;
    }
    let mut n = 0;
    for i in 0..points.len() {
        if to[i] != NONE {
            to[i] = n;
            points[n as usize] = points[i];
            n += 1;
        }
    }
    points.truncate(n as usize);
    for i in triangles.iter_mut().flatten() {
        *i = to[*i as usize];
    }
}
