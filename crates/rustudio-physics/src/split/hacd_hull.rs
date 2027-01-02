//! Derived from HACD by Khaled Mamou (hacdICHull.cpp, hacdManifoldMesh.cpp,
//! hacdCircularList.h), Copyright (c) 2011 Khaled Mamou, BSD-3-Clause: see
//! LICENSE-HACD. Rewritten in Rust.
//!
//! A convex hull that takes in one point after the other (the incremental
//! algorithm of O'Rourke's "Computational Geometry in C"): the faces a point
//! sees are taken away, and new ones join it to the edges around the gap.
//!
//! What a hull does differently here than in HACD is in precise.rs: what counts
//! as seen and as flat, and how a flat hull grows.

use glam::DVec3;

use super::precise::{Area, Plane, Sight};
use super::ring::{Ring, NONE};
use super::{Unsplit, Work};

#[derive(Clone)]
pub struct Corner {
    pub at: DVec3,
    /// Its number in the mesh.
    pub name: u32,
    /// The edge from here to the point that is being added.
    pub spoke: u32,
    /// The same for the two sides of a flat hull.
    pub flat_spokes: [u32; 2],
    /// How many edges end here.
    pub edges: u32,
    /// It stays until the next point is added, whatever becomes of its edges.
    pub kept: bool,
    pub added: bool,
}

#[derive(Clone)]
pub struct Edge {
    pub faces: [u32; 2],
    pub ends: [u32; 2],
    /// The face that takes the place of one that is seen.
    pub new_face: u32,
    /// Whether its two faces lie in one plane; None before that is looked at.
    pub flat: Option<bool>,
}

#[derive(Clone)]
pub struct Face {
    pub corners: [u32; 3],
    pub edges: [u32; 3],
    pub at: [DVec3; 3],
    pub area: Area,
    /// The plane it shares with its neighbours.
    pub plane: Option<Plane>,
    pub seen: bool,
}

/// What a point costs that is added, in steps: for itself, and for a face it is
/// compared with.
const POINT_STEPS: usize = 3000;
const FACE_STEPS: usize = 50;

#[derive(Clone, Default)]
pub struct Hull {
    pub corners: Ring<Corner>,
    pub edges: Ring<Edge>,
    pub faces: Ring<Face>,
    /// All corners lie in one plane.
    pub flat: bool,
    /// Something was added to it that has a volume.
    pub grew: bool,
    /// How many planes its faces share, for their numbers.
    pub planes: u32,
    /// The faces the point sees.
    pub seen: Vec<u32>,
    pub outdated: Vec<u32>,
    pub changed: Vec<u32>,
    new_faces: Vec<u32>,
}

impl Hull {
    /// Puts a point on the list. `build` makes it part of the hull.
    pub fn add_point(&mut self, at: DVec3, name: u32) {
        self.corners.add(Corner { at, name, spoke: NONE, flat_spokes: [NONE; 2], edges: 0, kept: false, added: false });
    }

    pub fn add_edge(&mut self, ends: [u32; 2]) -> u32 {
        for end in ends {
            self.corners[end].edges += 1;
        }
        self.edges.add(Edge { faces: [NONE; 2], ends, new_face: NONE, flat: None })
    }

    pub fn add_face(&mut self, corners: [u32; 3], edges: [u32; 3]) -> u32 {
        let at = corners.map(|c| self.corners[c].at);
        let face = self.faces.add(Face { corners, edges, at, area: Area::of(at), plane: None, seen: false });
        self.new_faces.push(face);
        face
    }

    /// Makes the listed points part of the hull. Points that lie on one line
    /// leave it without faces. False if its faces and edges don't fit together
    /// any more: the rounding can let a point see faces that aren't next to each
    /// other.
    pub fn build(&mut self, work: &Work) -> Result<bool, Unsplit> {
        self.grew = false;
        if self.corners.len() < 3 || self.faces.len() == 0 && !self.start() {
            return Ok(true);
        }
        // To the first point that isn't part of it.
        let head = self.corners.head;
        loop {
            let before = self.corners.before(self.corners.head);
            if before == head || self.corners[before].added {
                break;
            }
            self.corners.head = before;
        }
        while !self.corners[self.corners.head].added {
            let point = self.corners.head;
            self.corners[point].added = true;
            work.spend(POINT_STEPS + self.faces.len() * FACE_STEPS)?;
            let changed = match self.look() {
                Sight::Hidden => {
                    self.corners.remove(point);
                    false
                }
                Sight::Seen => {
                    self.grew = true;
                    self.flat = false;
                    self.cover();
                    true
                }
                Sight::Flat => {
                    self.flat = true;
                    if !self.cover_flat() {
                        return Ok(false);
                    }
                    true
                }
            };
            if changed {
                self.clean_edges();
                for face in self.seen.drain(..) {
                    self.faces.remove(face);
                }
                self.clean_corners();
                self.corners.head = self.corners.next(self.corners.head);
                if !self.fits() {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }

    /// A triangle with two sides, from the first three points that aren't on one
    /// line. The next point becomes one that isn't in its plane.
    fn start(&mut self) -> bool {
        let mut a = self.corners.head;
        let [b, c] = loop {
            let b = self.corners.next(a);
            let c = self.corners.next(b);
            if !Area::of([a, b, c].map(|i| self.corners[i].at)).narrow {
                break [b, c];
            }
            a = b;
            if a == self.corners.head {
                return false;
            }
        };
        for i in [a, b, c] {
            self.corners[i].added = true;
        }
        let edges = [[a, b], [b, c], [c, a]].map(|ends| self.add_edge(ends));
        let front = self.add_face([a, b, c], edges);
        for (edge, ends) in edges.into_iter().zip([[a, c], [b, a], [c, b]]) {
            self.edges[edge].ends = ends;
        }
        let back = self.add_face([c, b, a], [edges[2], edges[1], edges[0]]);
        for edge in edges {
            self.edges[edge].faces = [front, back];
        }
        self.new_faces.clear();

        let head = self.corners.next(c);
        self.corners.head = head;
        let [a, b, c] = [a, b, c].map(|i| self.corners[i].at);
        let mut d = head;
        while (a - self.corners[d].at).dot((b - self.corners[d].at).cross(c - self.corners[d].at)) == 0.0 {
            d = self.corners.next(d);
            if self.corners[d].added {
                self.flat = true;
                return true;
            }
        }
        if d != head {
            let (first, other) = (self.corners[head].clone(), self.corners[d].clone());
            (self.corners[head].at, self.corners[head].name) = (other.at, other.name);
            (self.corners[d].at, self.corners[d].name) = (first.at, first.name);
        }
        true
    }

    /// Joins the head to the edges around the faces it sees.
    fn cover(&mut self) {
        let point = self.corners.head;
        self.outdated.clear();
        self.changed.clear();
        let edges: Vec<u32> = self.edges.numbers().collect();
        for edge in edges {
            match self.edges[edge].faces.map(|f| self.faces[f].seen) {
                [true, true] => self.outdated.push(edge),
                [false, false] => {}
                _ => {
                    let face = self.cone_face(edge, point);
                    self.edges[edge].new_face = face;
                    self.changed.push(edge);
                }
            }
        }
    }

    fn cone_face(&mut self, edge: u32, point: u32) -> u32 {
        let ends = self.edges[edge].ends;
        let spokes = ends.map(|end| {
            if self.corners[end].spoke == NONE {
                self.corners[end].spoke = self.add_edge([end, point]);
            }
            self.corners[end].spoke
        });
        // Around it the way the face went that it takes the place of.
        let faces = self.edges[edge].faces;
        let old = if self.faces[faces[0]].seen { faces[0] } else { faces[1] };
        let corners = self.faces[old].corners;
        let forward = (0..3).any(|i| corners[i] == ends[0] && corners[(i + 1) % 3] == ends[1]);
        let face = if forward {
            self.add_face([ends[0], ends[1], point], [edge, spokes[0], spokes[1]])
        } else {
            self.add_face([ends[1], ends[0], point], [spokes[0], edge, spokes[1]])
        };
        for spoke in spokes {
            self.join(spoke, face);
        }
        for spoke in spokes {
            self.look_across(spoke);
        }
        face
    }

    pub fn join(&mut self, edge: u32, face: u32) {
        if let Some(free) = self.edges[edge].faces.iter_mut().find(|f| **f == NONE) {
            *free = face;
        }
    }

    fn clean_edges(&mut self) {
        for edge in std::mem::take(&mut self.changed) {
            let Edge { faces, new_face, .. } = self.edges[edge];
            if new_face != NONE {
                let first = if self.flat { faces[0] == NONE } else { self.faces[faces[0]].seen };
                self.edges[edge].faces[usize::from(!first)] = new_face;
                self.edges[edge].new_face = NONE;
            }
            self.look_across(edge);
        }
        for edge in self.outdated.drain(..) {
            for end in self.edges[edge].ends {
                self.corners[end].edges -= 1;
            }
            self.edges.remove(edge);
        }
    }

    /// Takes away the corners no edge ends at any more. The newest is looked at
    /// when the next one is added.
    fn clean_corners(&mut self) {
        let head = self.corners.head;
        self.corners[head].kept = self.corners[head].edges > 0;
        let mut at = self.corners.before(head);
        loop {
            let before = self.corners.before(at);
            let corner = &mut self.corners[at];
            if corner.added && corner.edges == 0 && !corner.kept {
                self.corners.remove(at);
            } else {
                corner.spoke = NONE;
                corner.flat_spokes = [NONE; 2];
                corner.kept = false;
            }
            at = before;
            if at == head || !self.corners[at].added {
                return;
            }
        }
    }

    /// Every edge of a new face has two faces, and the new face is one of them.
    /// (The others fitted together before.)
    fn fits(&mut self) -> bool {
        std::mem::take(&mut self.new_faces).into_iter().all(|f| {
            self.faces[f].edges.iter().all(|&e| {
                let faces = self.edges[e].faces;
                !faces.contains(&NONE) && faces.iter().filter(|o| **o == f).count() == 1
            })
        })
    }
}
