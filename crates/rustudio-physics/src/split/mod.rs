//! Splits a mesh into the convex pieces it collides with: tunable.rs for
//! Tunable, halves.rs for a union's Default, shells.rs for a MeshPart's, and
//! hacd.rs for PreciseConvexDecomposition. The other files are their steps.

mod cells;
mod edges;
mod grid;
pub mod hacd;
mod hacd_hull;
pub mod halves;
mod heap;
mod hull;
mod merge;
mod precise;
mod ring;
mod select;
pub mod shells;
mod solids;
#[cfg(test)]
mod tests;
pub mod tunable;
mod whole;
mod winding;

use std::sync::atomic::{AtomicU64, Ordering};

use glam::Vec3;

/// What splitting a mesh may cost. It is counted in steps of about a
/// nanosecond instead of timed, so a mesh is split or not split everywhere
/// alike.
pub struct Work<'a> {
    left: AtomicU64,
    stop: &'a (dyn Fn() -> bool + Sync),
}

/// Why a mesh has no pieces.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unsplit {
    Stopped,
    TooMuchWork,
    /// Nothing of it has an area, or its numbers can't be used.
    NoSurface,
}

impl<'a> Work<'a> {
    pub fn new(most: u64, stop: &'a (dyn Fn() -> bool + Sync)) -> Work<'a> {
        Work { left: AtomicU64::new(most), stop }
    }

    /// Call before the steps are taken.
    fn spend(&self, steps: usize) -> Result<(), Unsplit> {
        if (self.stop)() {
            return Err(Unsplit::Stopped);
        }
        let took = self.left.try_update(Ordering::Relaxed, Ordering::Relaxed, |left| left.checked_sub(steps as u64));
        took.map(|_| ()).map_err(|_| Unsplit::TooMuchWork)
    }

    /// The steps not taken.
    #[cfg(test)]
    pub fn left(&self) -> u64 {
        self.left.load(Ordering::Relaxed)
    }
}

#[derive(Default)]
struct Mesh {
    points: Vec<Vec3>,
    triangles: Vec<[u32; 3]>,
}
