//! How often a triangle mesh winds around a point (1 inside a closed mesh, 0
//! outside, in between near the holes of an open one), from a tree of its
//! triangles. Far branches count as one dipole and its first correction
//! (Barill, Dickson, Schmidt, Levin and Jacobson, "Fast Winding Numbers for
//! Soups and Clouds", 2018).
//!
//! What that leaves out shows in the distances (grid.rs), and between equally
//! good merges the last digit decides. So the shape of the tree and the order
//! of the sums are fixed, and tests depend on them.

use glam::Vec3;

use super::select::nth_element;

/// The most triangles of a branch that isn't divided.
const LEAF: usize = 16;
/// A branch is far at this many times its radius, as in the paper.
const FAR: f32 = 2.0;

struct Node {
    centre: Vec3,
    radius_squared: f32,
    normal: Vec3,
    /// The correction: symmetric, and nothing along the diagonal (xx, yy) and
    /// (xy, xz, yz).
    along: [f32; 2],
    across: [f32; 3],
    /// Triangles `first..first + count`, or the four nodes from `first`.
    first: u32,
    count: u32,
}

pub struct Winding {
    nodes: Vec<Node>,
    triangles: Vec<[Vec3; 3]>,
}

/// The solid angle of a triangle seen from `p`, halved (Van Oosterom and
/// Strackee, 1983). The order of the operations is part of it: the sign for
/// points in a patch's plane decides which patches bound one solid.
pub fn half_angle([a, b, c]: &[Vec3; 3], p: Vec3) -> f32 {
    let (a, b, c) = (*a - p, *b - p, *c - p);
    let length = |v: Vec3| (v.x * v.x + v.y * v.y + v.z * v.z).sqrt();
    let (la, lb, lc) = (length(a), length(b), length(c));
    if la == 0.0 || lb == 0.0 || lc == 0.0 {
        return 0.0;
    }
    let (a, b, c) = (a / la, b / lb, c / lc);
    let (u, v) = (b - a, c - a);
    let x = u.y * v.z - u.z * v.y;
    let y = u.z * v.x - v.z * u.x;
    let z = u.x * v.y - v.x * u.y;
    let volume = (y * a.y + x * a.x) + z * a.z;
    if volume == 0.0 {
        return 0.0;
    }
    let ab = a.z * b.z + (a.x * b.x + a.y * b.y);
    let bc = c.z * b.z + (b.x * c.x + b.y * c.y);
    let ac = c.z * a.z + (a.y * c.y + a.x * c.x);
    let base = ((ab + 1.0) + bc) + ac;
    f64::from(volume).atan2(f64::from(base)) as f32
}

impl Winding {
    pub fn new(mut triangles: Vec<[Vec3; 3]>) -> Winding {
        let n = triangles.len();
        let mut nodes = vec![Node::of(&triangles)];
        let mut open = vec![(0usize, 0usize, n)];
        while let Some((node, from, to)) = open.pop() {
            if to - from <= LEAF {
                (nodes[node].first, nodes[node].count) = (from as u32, (to - from) as u32);
                continue;
            }
            // In half, and each half again.
            let half = (from + to) / 2;
            halve(&mut triangles[from..to], half - from);
            let (left, right) = ((from + half) / 2, (half + to) / 2);
            halve(&mut triangles[from..half], left - from);
            halve(&mut triangles[half..to], right - half);
            let first = nodes.len();
            nodes[node].first = first as u32;
            for (k, (from, to)) in [(from, left), (left, half), (half, right), (right, to)].into_iter().enumerate() {
                nodes.push(Node::of(&triangles[from..to]));
                open.push((first + k, from, to));
            }
        }
        Winding { nodes, triangles }
    }

    /// About how many steps `around` takes.
    pub fn steps(&self) -> usize {
        200 * (1 + self.nodes.len().ilog2() as usize)
    }

    pub fn around(&self, p: Vec3) -> f32 {
        // (Three more at each level, and every level has a quarter of the triangles.)
        let mut open = [0u32; 64];
        let mut n = 1;
        let mut sum = [0.0f32; 4];
        while n > 0 {
            n -= 1;
            let node = &self.nodes[open[n] as usize];
            if node.count > 0 {
                for four in self.triangles[node.first as usize..(node.first + node.count) as usize].chunks(4) {
                    for (sum, t) in sum.iter_mut().zip(four) {
                        let half = quick_half_angle(t, p);
                        *sum += half + half;
                    }
                }
                continue;
            }
            for (k, sum) in sum.iter_mut().enumerate() {
                let i = node.first + k as u32;
                match self.nodes[i as usize].from_afar(p) {
                    Some(angle) => *sum += angle,
                    None => {
                        open[n] = i;
                        n += 1;
                    }
                }
            }
        }
        ((sum[2] + sum[3]) + (sum[0] + sum[1])) * (0.25 * std::f32::consts::FRAC_1_PI)
    }
}

/// The same to four digits, with the arctangent from Hastings, "Approximations
/// for Digital Computers" (1955). Unlike a platform's own it is the same
/// everywhere.
fn quick_half_angle([a, b, c]: &[Vec3; 3], p: Vec3) -> f32 {
    use std::f32::consts::{FRAC_PI_2, PI};
    let (a, b, c) = (*a - p, *b - p, *c - p);
    let (la, lb, lc) = (a.length(), b.length(), c.length());
    let volume = c_dot(a, b.cross(c));
    let base = c_dot(a, c) * lb + (c_dot(b, c) * la + (c_dot(a, b) * lc + la * lb * lc));
    if volume == 0.0 && base == 0.0 {
        return if base.is_sign_negative() { PI } else { 0.0 }.copysign(volume);
    }
    let steep = base.abs() < volume.abs();
    let t = if steep { base / volume } else { volume / base };
    let s = t * t;
    let near = [0.052_653_32, -0.116_432_87, 0.193_543_46, -0.332_623_48, 0.999_977_2].iter().fold(-0.011_721_2f32, |sum, k| sum * s + k) * t;
    let angle = if steep { FRAC_PI_2.copysign(t) - near } else { near };
    if base < 0.0 { PI.copysign(volume) + angle } else { angle }
}

/// (Added up x, y, z.)
fn c_dot(a: Vec3, b: Vec3) -> f32 {
    (a.x * b.x + a.y * b.y) + a.z * b.z
}

impl Node {
    fn of(triangles: &[[Vec3; 3]]) -> Node {
        const THIRD: f32 = 1.0 / 3.0;
        let normal_of = |t: &[Vec3; 3]| (t[1] - t[0]).cross(t[2] - t[0]) * 0.5;
        let middle = |t: &[Vec3; 3]| (t[0] + t[1] + t[2]) * THIRD;
        let (mut area, mut centre) = (0.0, Vec3::ZERO);
        for t in triangles {
            let own = normal_of(t).length();
            area += own;
            centre += middle(t) * own;
        }
        let centre = if area > 0.0 { centre * (1.0 / area) } else { Vec3::ZERO };
        let (mut normal, mut radius_squared) = (Vec3::ZERO, 0.0f32);
        let mut spread = [Vec3::ZERO; 3];
        for t in triangles {
            let n = normal_of(t);
            let e = middle(t) - centre;
            normal += n;
            for k in 0..3 {
                spread[k] += e * n[k];
            }
            for p in t {
                radius_squared = radius_squared.max((centre - *p).length_squared());
            }
        }
        let [x, y, z] = spread;
        let third = (x.x + y.y + z.z) / 3.0;
        Node {
            centre,
            radius_squared,
            normal,
            along: [x.x - third, y.y - third],
            across: [(x.y + y.x) * 0.5, (x.z + z.x) * 0.5, (y.z + z.y) * 0.5],
            first: 0,
            count: 0,
        }
    }

    /// Its solid angle from `p`, when it is far enough to be one thing.
    fn from_afar(&self, p: Vec3) -> Option<f32> {
        let d = self.centre - p;
        let r2 = d.length_squared();
        if r2 <= self.radius_squared * (FAR * FAR) {
            return None;
        }
        let mut one = 1.0 / r2.sqrt();
        for _ in 0..2 {
            one *= 1.5 - (r2 * one) * (one * 0.5);
        }
        let cube = one * (one * one);
        let u = d * one;
        let ([xx, yy], [xy, xz, yz]) = (self.along, self.across);
        let dipole = c_dot(d * cube, self.normal);
        let square = (0.0 - (xx + yy)) * u.z * u.z + (yy * u.y * u.y + xx * u.x * u.x);
        let mixed = u.y * yz * u.z + (u.x * xz * u.z + xy * u.x * u.y);
        Some(((mixed + mixed) + square) * -3.0 * cube + dipole)
    }
}

/// Orders triangles along the longest side of their box so that those before
/// `nth` are not after those behind it.
fn halve(triangles: &mut [[Vec3; 3]], nth: usize) {
    let low = |t: &[Vec3; 3]| t[0].min(t[1]).min(t[2]);
    let high = |t: &[Vec3; 3]| t[0].max(t[1]).max(t[2]);
    let (lo, hi) = triangles.iter().fold((Vec3::INFINITY, Vec3::NEG_INFINITY), |(lo, hi), t| (lo.min(low(t)), hi.max(high(t))));
    let axis = (hi - lo).max_position();
    nth_element(triangles, nth, |t| (low(t)[axis] + high(t)[axis]) * 0.5);
}
