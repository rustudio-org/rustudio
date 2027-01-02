//! Derived from btPersistentManifold.cpp of Bullet 2.82, Copyright (c) 2003-2006
//! Erwin Coumans, zlib licence: see LICENSE-BULLET. This is an altered version:
//! rewritten in Rust. A new point goes on with the impulses of a lost one, a full list keeps a
//! point that is about as good as the new one, and `RESTLESS` is new.
//!
//! The points that hold two parts together when one has several pieces, a MeshPart or a union.
//!
//! The pair has one list of at most four points, however many pieces the parts have. As observed
//! in Studio 0.751, which shows four contact points under a table on eight legs. Here the list is
//! kept like Bullet's persistent manifold: each piece offers the one point where it is closest to the
//! other part, and a full list gives up the point that leaves the widest area, never the
//! deepest. A part turning on the floor, or loaded over one leg, goes as in Studio with this
//! choice. It doesn't with the four widest points, or with all of them.

use glam::Vec3;
use rapier3d::prelude as rp;

use super::body;

pub(super) const MOST: usize = 4;

/// Two points closer than this on the first part are one. A point is given up when the parts have
/// come apart there, or slid, by more.
const BREAKING: f32 = 0.02;

/// Where the parts have slid by no more than `STILL` since a point is there, a new one takes its
/// place in a full list only if it is deeper by more than `DEEPER` or widens the area by more than a
/// tenth. Otherwise the pieces' points take turns in the list, and a stack can shake for long.
const STILL: f32 = 0.002;
const DEEPER: f32 = 0.005;
const WIDER: f32 = 1.1;

/// When all points were given up in this many ticks one after the other, a piece offers all its
/// points if there are too few to stand on. Otherwise a part of two pieces can rock for ever, on
/// one point under each.
const RESTLESS: u8 = 4;

#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Point {
    /// On each part, in its own space.
    a: Vec3,
    b: Vec3,
    /// Out of the first part, in the world.
    pub n: Vec3,
    /// Below 0 where the parts overlap.
    pub sep: f32,
    /// Whose impulses the solver goes on with. Never 0 in a finished list.
    pub id: i32,
    /// It is from an earlier tick, and the parts have slid there by no more than `STILL`.
    still: bool,
}

#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Held {
    points: [Point; MOST],
    len: usize,
    ids: i32,
    restless: u8,
}

impl Held {
    pub fn points(&self) -> &[Point] {
        &self.points[..self.len]
    }

    /// Where a point is in the world, on the first part.
    pub fn place(&self, p: &Point, a: &rp::Pose) -> Vec3 {
        body::v(*a * body::rv(p.a))
    }

    /// This tick's list from the last one's and from the pieces that are close.
    pub fn update(&mut self, a: &rp::Pose, b: &rp::Pose, pieces: &[rp::ContactManifold]) {
        let was = *self;
        self.refresh(a, b);
        self.restless = if was.len > 0 && self.len == 0 { self.restless.saturating_add(1) } else { 0 };
        let touching = || pieces.iter().filter(|m| m.data.solver_flags.contains(rp::SolverFlags::COMPUTE_RIGID_IMPULSES));
        let point = |m: &rp::ContactManifold, p: &rp::TrackedContact<_>| {
            let on = |piece: Option<&rp::Pose>, p| body::v(piece.map_or(p, |piece| *piece * p));
            let turned = m.subshape_pos1().map_or(a.rotation, |piece| a.rotation * piece.rotation);
            Point {
                a: on(m.subshape_pos1(), p.local_p1),
                b: on(m.subshape_pos2(), p.local_p2),
                n: body::v(turned * m.local_n1),
                sep: p.dist,
                id: 0,
                still: false,
            }
        };
        for m in touching() {
            // The closest point comes last and has no features.
            let closest = m.points.iter().rev().find(|p| p.fid1.is_unknown() && p.fid2.is_unknown());
            if let Some(p) = closest.or(m.points.first()).filter(|p| p.dist <= 0.0) {
                self.add(point(m, p));
            }
        }
        if self.restless >= RESTLESS && self.len < 3 {
            for m in touching() {
                for p in m.points.iter().filter(|p| p.dist <= 0.0) {
                    self.add(point(m, p));
                }
            }
        }
        // A new point goes on with the impulses of the one it replaced, or else of one that is gone.
        // Without that, a stack of such parts never comes to rest: some piece's point is always
        // replaced by another's.
        let lost = |now: &Self| was.points().iter().rev().map(|p| p.id).find(|id| now.points().iter().all(|p| p.id != *id));
        for i in 0..self.len {
            if self.points[i].id == 0 {
                self.points[i].id = lost(self).unwrap_or_else(|| {
                    self.ids += 1;
                    self.ids
                });
            }
        }
    }

    fn refresh(&mut self, a: &rp::Pose, b: &rp::Pose) {
        for i in (0..self.len).rev() {
            let p = &mut self.points[i];
            let apart = body::v(*b * body::rv(p.b)) - body::v(*a * body::rv(p.a));
            p.sep = apart.dot(p.n);
            let slid = (apart - p.n * p.sep).length_squared();
            p.still = slid <= STILL * STILL;
            if p.sep > BREAKING || slid > BREAKING * BREAKING {
                self.len -= 1;
                self.points[i] = self.points[self.len];
            }
        }
    }

    fn add(&mut self, mut new: Point) {
        let mut nearest = (BREAKING * BREAKING, None);
        for (i, p) in self.points().iter().enumerate() {
            let d = p.a.distance_squared(new.a);
            if d < nearest.0 {
                nearest = (d, Some(i));
            }
        }
        if let Some(i) = nearest.1 {
            new.id = self.points[i].id;
            self.points[i] = new;
        } else if self.len < MOST {
            self.points[self.len] = new;
            self.len += 1;
        } else {
            let i = self.replaced(&new);
            let old = self.points[i];
            if !old.still || new.sep < old.sep - DEEPER || self.area(i, &new) > self.area(i, &old) * WIDER {
                new.id = old.id;
                self.points[i] = new;
            }
        }
    }

    /// The point that leaves the widest area with `new` in its place. The deepest one stays.
    fn replaced(&self, new: &Point) -> usize {
        let mut deepest = (new.sep, MOST);
        for (i, p) in self.points.iter().enumerate() {
            if p.sep < deepest.0 {
                deepest = (p.sep, i);
            }
        }
        let mut widest = (-1.0, 0);
        for i in 0..MOST {
            let area = if i == deepest.1 { 0.0 } else { self.area(i, new) };
            if area > widest.0 {
                widest = (area, i);
            }
        }
        widest.1
    }

    /// Of the full list with `p` in the place of one, squared and four times too large.
    fn area(&self, i: usize, p: &Point) -> f32 {
        let [from, c, d] = [[1, 2, 3], [0, 2, 3], [0, 1, 3], [0, 1, 2]][i].map(|k| self.points[k].a);
        (p.a - from).cross(d - c).length_squared()
    }
}
