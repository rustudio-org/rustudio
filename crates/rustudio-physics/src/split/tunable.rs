//! CollisionFidelity.Tunable: a mesh is split along its concave edges once, and
//! a CollisionPrecision says how many of the pieces are merged again.

use glam::Vec3;

use super::grid::DistanceGrid;
use super::hull::{compact, Hull};
use super::merge::{self, Merge};
use super::edges::ConcaveEdges;
use super::solids::{root, Edges, Solids};
use super::winding::Winding;
use super::{Mesh, Unsplit, Work};

/// The box the mesh is scaled into, and how much of it is the mesh: a tenth of
/// the mesh is left around it. With this the pieces match Studio 0.751's.
const ROOM: f32 = 2.0;
const LONGEST: f32 = ROOM / 1.1;
/// Merges that reach no farther out of the mesh than this many studs are made
/// when no precision is chosen. With this a part starts with the precision it has in
/// Studio 0.751.
const AUTOMATIC_REACH: f32 = 0.8;

/// A convex piece: its corners, and the outward triangles between them.
pub struct Piece {
    pub points: Vec<Vec3>,
    pub triangles: Vec<[u32; 3]>,
}

impl Piece {
    /// The hull of `points`; None when they are all on one line.
    pub fn around(points: &[Vec3]) -> Option<Piece> {
        let (mut points, mut triangles) = (points.to_vec(), Vec::new());
        Hull::clean().triangles(&points, &mut triangles);
        compact(&mut points, &mut triangles);
        (!points.is_empty()).then_some(Piece { points, triangles })
    }

    pub fn bounds(&self) -> (Vec3, Vec3) {
        self.points.iter().fold((Vec3::INFINITY, Vec3::NEG_INFINITY), |(lo, hi), p| (lo.min(*p), hi.max(*p)))
    }
}

/// A mesh split as finely as it gets, and how to merge the pieces.
pub struct Split {
    pieces: Vec<Vec<Vec3>>,
    merges: Vec<Merge>,
}

/// How many of the merges are made at a precision: its cube is the share left
/// out, so that the number of pieces matches Studio 0.751's.
pub(super) fn merges_at(precision: f32, merges: usize) -> usize {
    (merges as f32 * (1.0 - precision.powi(3)).clamp(0.0, 1.0)).round() as usize
}

impl Split {
    /// Splits the mesh with these points (corners shared or not).
    pub fn new(points: &[Vec3], triangles: &[[u32; 3]], work: &Work) -> Result<Split, Unsplit> {
        work.spend(triangles.len() * 1000)?;
        // Points in one place are one, numbered by where they are.
        let mut order: Vec<u32> = (0..points.len() as u32).collect();
        // (Adding zero makes -0 the same place as 0.)
        let key = |i: u32| points[i as usize] + 0.0;
        order.sort_by(|&a, &b| {
            let (a, b) = (key(a), key(b));
            a.x.total_cmp(&b.x).then(a.y.total_cmp(&b.y)).then(a.z.total_cmp(&b.z))
        });
        let mut number = vec![0; points.len()];
        let mut own: Vec<Vec3> = Vec::new();
        for &i in &order {
            if own.last() != Some(&key(i)) {
                own.push(key(i));
            }
            number[i as usize] = own.len() as u32 - 1;
        }
        let (mut lo, mut hi) = (Vec3::INFINITY, Vec3::NEG_INFINITY);
        for p in &own {
            if !p.is_finite() {
                return Err(Unsplit::NoSurface);
            }
            lo = lo.min(*p);
            hi = hi.max(*p);
        }
        let longest = (hi - lo).max_element();
        let centre = (lo + hi) * 0.5;
        let scale = ROOM / (longest * 0.1 + longest);
        // (Not for sizes past what a number can hold.)
        if triangles.is_empty() || !centre.is_finite() || !(scale.is_normal() && (1.0 / scale).is_normal()) {
            return Err(Unsplit::NoSurface);
        }
        let mesh = Mesh {
            points: own.iter().map(|p| (*p - centre) * scale).collect(),
            triangles: triangles.iter().map(|t| t.map(|i| number[i as usize])).collect(),
        };
        let soup: Vec<[Vec3; 3]> = mesh.triangles.iter().map(|t| t.map(|i| mesh.points[i as usize])).collect();
        let winding = Winding::new(soup.clone());
        let edges = Edges::new(&mesh);
        let solids = Solids::new(&edges, &winding, work)?;
        let grid = || DistanceGrid::new(&soup, &winding, work);
        let (mut pieces, merges) = merge::order(solids, &ConcaveEdges::new(&edges), grid, work)?;
        let back = 1.0 / scale;
        for p in pieces.iter_mut().flatten() {
            *p = *p * back + centre;
        }
        Ok(Split { pieces, merges })
    }

    /// The pieces at a precision from 0 to 1.
    pub fn pieces(&self, precision: f32) -> Vec<Piece> {
        self.merged(merges_at(precision, self.merges.len()))
    }

    /// The precision a part starts with whose longest side is `longest`.
    pub fn automatic_precision(&self, longest: f32) -> f32 {
        let limit = (AUTOMATIC_REACH / longest).min(1.0) * LONGEST;
        let merges = self.merges.iter().take_while(|m| m.limit <= limit).count();
        if merges == 0 { 1.0 } else { (1.0 - merges as f32 / self.merges.len() as f32).cbrt() }
    }

    fn merged(&self, merges: usize) -> Vec<Piece> {
        let mut sets: Vec<u32> = (0..self.pieces.len() as u32).collect();
        for m in &self.merges[..merges.min(self.merges.len())] {
            let (a, b) = (root(&mut sets, m.pair.0), root(&mut sets, m.pair.1));
            sets[b as usize] = a;
        }
        let mut members: Vec<(u32, u32)> = (0..self.pieces.len() as u32).map(|i| (root(&mut sets, i), i)).collect();
        members.sort_unstable();
        let (mut hull, mut triangles) = (Hull::clean(), Vec::new());
        let mut out = Vec::new();
        for set in members.chunk_by(|a, b| a.0 == b.0) {
            let mut points: Vec<Vec3> = set.iter().flat_map(|m| &self.pieces[m.1 as usize]).copied().collect();
            hull.triangles(&points, &mut triangles);
            compact(&mut points, &mut triangles);
            if !points.is_empty() {
                out.push(Piece { points, triangles: triangles.clone() });
            }
        }
        out
    }
}
