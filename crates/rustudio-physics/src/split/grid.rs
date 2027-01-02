//! The distance to a mesh's surface (negative inside) on a grid of about 124
//! cells along its longest side. Cells near the surface hold the exact
//! distance, the others what sweeping it outward gives (Zhao, "A fast sweeping
//! method for Eikonal equations", 2005).

use glam::{IVec3, Vec3};
use rapier3d::rayon::prelude::*;

use super::winding::Winding;
use super::{Unsplit, Work};

const FAR: f32 = f32::MAX;
/// Cells along the longest side. With this many the pieces match Studio 0.751's.
const ALONG: f32 = 124.0;

pub struct DistanceGrid {
    cells: Vec<f32>,
    size: [i32; 3],
    /// The world axis of each grid axis, longest first.
    axes: [usize; 3],
    cell: f32,
    origin: Vec3,
    low: Vec3,
    high: Vec3,
    /// Steps in `cells` and last cell by world axis.
    step: IVec3,
    last: IVec3,
}

/// The squared distance from `p` to a triangle, by which of its corners, edges
/// or inside is closest (Ericson, "Real-Time Collision Detection", 5.1.5).
pub fn distance_squared(p: Vec3, [a, b, c]: &[Vec3; 3]) -> f32 {
    let (ab, ac, ap) = (*b - *a, *c - *a, p - *a);
    let (d1, d2) = (ab.dot(ap), ac.dot(ap));
    if d1 <= 0.0 && d2 <= 0.0 {
        return ap.length_squared();
    }
    let bp = p - *b;
    let (d3, d4) = (ab.dot(bp), ac.dot(bp));
    if d3 >= 0.0 && d4 <= d3 {
        return bp.length_squared();
    }
    let cp = p - *c;
    let (d5, d6) = (ab.dot(cp), ac.dot(cp));
    if d6 >= 0.0 && d5 <= d6 {
        return cp.length_squared();
    }
    let vc = d1 * d4 - d2 * d3;
    if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
        return (ap - ab * (1.0 / (d1 - d3) * d1)).length_squared();
    }
    let vb = d2 * d5 - d1 * d6;
    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
        return (ap - ac * (1.0 / (d2 - d6) * d2)).length_squared();
    }
    let va = d3 * d6 - d4 * d5;
    if va <= 0.0 && d4 - d3 >= 0.0 && d5 - d6 >= 0.0 {
        return (bp - (*c - *b) * (1.0 / ((d5 - d6) + (d4 - d3)) * (d4 - d3))).length_squared();
    }
    let k = 1.0 / (va + vb + vc);
    ((ap - ab * (vb * k)) - ac * (k * vc)).length_squared()
}

impl DistanceGrid {
    pub fn new(triangles: &[[Vec3; 3]], winding: &Winding, work: &Work) -> Result<DistanceGrid, Unsplit> {
        let (mut lo, mut hi) = (Vec3::INFINITY, Vec3::NEG_INFINITY);
        for p in triangles.iter().flatten() {
            lo = lo.min(*p);
            hi = hi.max(*p);
        }
        let side = hi - lo;
        // Longest side first; of equal ones x before y before z.
        let mut axes = [0, 1, 2];
        axes.sort_by(|&a, &b| side[b].total_cmp(&side[a]));
        let cell = side[axes[0]] / ALONG;
        if cell <= 0.0 || !cell.is_finite() {
            return Err(Unsplit::NoSurface);
        }
        let border = cell + cell;
        let (low, high) = (lo - border, hi + border);
        let to_grid = |v: Vec3| Vec3::from_array(axes.map(|a| v[a]));
        let (origin, end) = (to_grid(low), to_grid(high));
        let size = ((end - origin) / cell).to_array().map(|n| n as i32);
        let count = size.iter().map(|&n| n as usize).product::<usize>();
        let mut grid = DistanceGrid {
            cells: vec![FAR; count],
            size,
            axes,
            cell,
            origin,
            low,
            high,
            step: IVec3::ZERO,
            last: IVec3::ZERO,
        };
        let steps = [1, size[0], size[0] * size[1]];
        for k in 0..3 {
            grid.step[axes[k]] = steps[k];
            grid.last[axes[k]] = size[k] - 1;
        }
        grid.mark(triangles, work)?;
        grid.sign(winding, work)?;
        for _ in 0..4 {
            if grid.sweep(work)? {
                break;
            }
        }
        Ok(grid)
    }

    fn at(&self, i: i32, j: i32, k: i32) -> usize {
        ((k * self.size[1] + j) * self.size[0] + i) as usize
    }

    /// Squared distances of the cells next to each triangle.
    fn mark(&mut self, triangles: &[[Vec3; 3]], work: &Work) -> Result<(), Unsplit> {
        let (cell, half) = (self.cell, self.cell * 0.5);
        let reach = half * 1.1;
        let near = (cell * 1.5) * (cell * 1.5);
        let per_cell = 1.0 / cell;
        let on_axes = |p: Vec3| Vec3::from_array(self.axes.map(|a| p[a]));
        for t in triangles {
            let cell_of = |p: Vec3| ((on_axes(p) - self.origin) * per_cell).floor().as_ivec3().clamp(IVec3::ZERO, IVec3::from_array(self.size) - 1);
            let from = cell_of(t[0].min(t[1]).min(t[2]) - reach);
            let to = cell_of(t[0].max(t[1]).max(t[2]) + reach);
            work.spend((to - from + 1).element_product() as usize * 12)?;
            let centre = |i: i32, k: usize| (i as f32 * cell + half) + self.origin[k];
            let mut p = Vec3::ZERO;
            for k in from.z..=to.z {
                p[self.axes[2]] = centre(k, 2);
                for j in from.y..=to.y {
                    p[self.axes[1]] = centre(j, 1);
                    let row = self.at(0, j, k);
                    for i in from.x..=to.x {
                        p[self.axes[0]] = centre(i, 0);
                        let d = distance_squared(p, t);
                        let slot = &mut self.cells[row + i as usize];
                        if d < near && d < *slot {
                            *slot = d;
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn sign(&mut self, winding: &Winding, work: &Work) -> Result<(), Unsplit> {
        let near = self.cells.iter().filter(|&&d| d != FAR).count();
        work.spend(near * winding.steps())?;
        let ([across, down, _], axes, cell, origin) = (self.size, self.axes, self.cell, self.origin);
        self.cells.par_chunks_mut((across * down) as usize).enumerate().for_each(|(k, layer)| {
            for (n, d) in layer.iter_mut().enumerate().filter(|(_, d)| **d != FAR) {
                let g = IVec3::new(n as i32 % across, n as i32 / across, k as i32).as_vec3() * cell + origin + cell * 0.5;
                let mut p = Vec3::ZERO;
                for a in 0..3 {
                    p[axes[a]] = g[a];
                }
                *d = (1.0 - 2.0 * winding.around(p).abs()) * d.sqrt();
            }
        });
        Ok(())
    }

    /// One round of sweeps from the eight corners. Whether the last one left
    /// no cell without a distance.
    fn sweep(&mut self, work: &Work) -> Result<bool, Unsplit> {
        let h = self.cell;
        let exact = h * 1.5;
        let [nx, ny, nz] = self.size;
        let mut reached = true;
        for corner in 0..8 {
            work.spend(self.cells.len() * 8)?;
            reached = true;
            let order = |bit: i32, n: i32| move |i: i32| if corner & bit == 0 { i } else { n - 1 - i };
            let (ox, oy, oz) = (order(1, nx), order(2, ny), order(4, nz));
            for k in (0..nz).map(oz) {
                let (below, above) = ((k - 1).max(0), (k + 1).min(nz - 1));
                for j in (0..ny).map(oy) {
                    let (front, back) = ((j - 1).max(0), (j + 1).min(ny - 1));
                    let row = self.at(0, j, k);
                    let rows = [self.at(0, front, k), self.at(0, back, k), self.at(0, j, below), self.at(0, j, above)];
                    for i in (0..nx).map(ox) {
                        let at = row + i as usize;
                        let old = self.cells[at].abs();
                        if old < exact {
                            continue;
                        }
                        let i = i as usize;
                        let c = &self.cells;
                        let near = [c[row + i.saturating_sub(1)], c[row + (i + 1).min(nx as usize - 1)], c[rows[0] + i], c[rows[1] + i], c[rows[2] + i], c[rows[3] + i]];
                        if near.iter().all(|&d| d == FAR) {
                            reached = false;
                            continue;
                        }
                        let sign: i32 = near.iter().map(|&d| if d == FAR { 0 } else if d >= 0.0 { 1 } else { -1 }).sum();
                        let mut by_axis = [near[0].abs().min(near[1].abs()), near[2].abs().min(near[3].abs()), near[4].abs().min(near[5].abs())];
                        by_axis.sort_by(f32::total_cmp);
                        let [a, b, c] = by_axis;
                        let mut d = a + h;
                        if d > b + 1e-5 {
                            let s = (a + b) * -2.0;
                            d = ((s * s - 8.0 * (a * a + b * b - h * h)).max(0.0).sqrt() - s) * 0.25;
                            if d > c + 1e-5 {
                                let s = (a + b + c) * -2.0;
                                d = ((s * s - 12.0 * (a * a + b * b + c * c - h * h)).max(0.0).sqrt() - s) / 6.0;
                            }
                        }
                        if d < old {
                            self.cells[at] = if sign < 0 { -d } else { d };
                        }
                    }
                }
            }
        }
        Ok(reached)
    }

    /// The eight cells around `p` (x fastest) and where it is between them.
    fn around(&self, p: Vec3) -> ([f32; 8], Vec3) {
        let p = p.max(self.low + self.cell).min(self.high - self.cell);
        let g = (p - self.low) * (1.0 / self.cell);
        let base = (g - 0.5).floor();
        let i = base.as_ivec3();
        let from = i.max(IVec3::ZERO) * self.step;
        let to = (i + 1).min(self.last).max(IVec3::ZERO) * self.step;
        let c = |k: usize| {
            let pick = |bit: usize, axis: usize| if k & bit == 0 { from[axis] } else { to[axis] };
            self.cells[(pick(1, 0) + pick(2, 1) + pick(4, 2)) as usize]
        };
        (std::array::from_fn(c), g - (base + 0.5))
    }

    pub fn distance(&self, p: Vec3) -> f32 {
        let (c, t) = self.around(p);
        let u = Vec3::ONE - t;
        let along = |k: usize| c[k] * u.x + c[k + 1] * t.x;
        (along(0) * u.y + along(2) * t.y) * u.z + (along(4) * u.y + along(6) * t.y) * t.z
    }

    /// The direction in which the distance grows most.
    fn uphill(&self, p: Vec3) -> Vec3 {
        let (c, t) = self.around(p);
        let u = Vec3::ONE - t;
        let x = |k: usize| c[k + 1] - c[k];
        let y = |k: usize| c[k + 2] - c[k];
        let z = |k: usize| c[k + 4] - c[k];
        let g = Vec3::new(
            (x(0) * u.y + x(2) * t.y) * u.z + (x(4) * u.y + x(6) * t.y) * t.z,
            (y(0) * u.x + y(1) * t.x) * u.z + (y(4) * u.x + y(5) * t.x) * t.z,
            (z(0) * u.x + z(1) * t.x) * u.y + (z(2) * u.x + z(3) * t.x) * t.y,
        );
        let l = g.length();
        if l > 0.0 { g / l } else { g }
    }

    /// Whether some point of the hull of `corners` is more than `limit` outside
    /// the mesh, looking uphill from `start` (Frank and Wolfe's method, 1956; 8 steps).
    /// Adds its steps to `steps`.
    pub fn leaves(&self, start: Vec3, corners: &[Vec3], limit: f32, steps: &mut usize) -> bool {
        let mut p = start;
        let mut here = self.distance(p);
        for _ in 0..8 {
            *steps += 50 + corners.len();
            let up = self.uphill(p);
            let mut best = (p, f32::MAX);
            for &c in corners {
                let d = -c.dot(up);
                if d < best.1 {
                    best = (c, d);
                }
            }
            let way = best.0 - p;
            let gain = up.dot(way);
            if gain < limit * 0.001 {
                break;
            }
            let there = self.distance(best.0);
            let bend = (there - here) - gain;
            let t = if bend < 0.0 { (-gain / (bend + bend)).min(1.0) } else { 1.0 };
            p += way * t;
            here = if t < 1.0 { self.distance(p) } else { there };
            if here > limit {
                return true;
            }
        }
        here > limit
    }
}
