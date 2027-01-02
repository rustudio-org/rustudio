//! Where a test speaks of Studio, its numbers are what Studio 0.751 made of the
//! same meshes.

use std::f64::consts::{PI, TAU};

use glam::DVec3;
use rapier3d::rayon::ThreadPoolBuilder;

use super::hull::volume_and_area;
use super::tunable::{merges_at, Piece, Split};
use super::*;

/// Triangles, three points each.
type Triangles = Vec<Vec3>;

fn quad(out: &mut Triangles, [a, b, c, d]: [Vec3; 4]) {
    out.extend([a, b, c, a, c, d]);
}

/// A box without the sides (-x, +x, -y, +y, -z, +z) in `skip`.
fn cuboid(lo: [f32; 3], hi: [f32; 3], skip: &[usize]) -> Triangles {
    let at = |i: usize| Vec3::from_array(std::array::from_fn(|k| if i >> k & 1 == 0 { lo[k] } else { hi[k] }));
    let mut out = Vec::new();
    for (side, corners) in [[0, 4, 6, 2], [1, 3, 7, 5], [0, 1, 5, 4], [2, 6, 7, 3], [0, 2, 3, 1], [4, 5, 7, 6]].into_iter().enumerate() {
        if !skip.contains(&side) {
            quad(&mut out, corners.map(at));
        }
    }
    out
}

/// An outline (counter-clockwise) from z 0 to `depth`.
fn prism(outline: &[(f32, f32)], depth: f32) -> Triangles {
    let side = |a: (f32, f32), b: (f32, f32), c: (f32, f32)| (b.0 - a.0) * (c.1 - a.1) - (b.1 - a.1) * (c.0 - a.0);
    let at = |i: usize, z: f32| Vec3::new(outline[i].0, outline[i].1, z);
    let mut left: Vec<usize> = (0..outline.len()).collect();
    let mut out = Vec::new();
    while left.len() > 2 {
        // The first corner that is an ear.
        let n = left.len();
        let ear = (0..n).find(|&k| {
            let [a, b, c] = [left[(k + n - 1) % n], left[k], left[(k + 1) % n]].map(|i| outline[i]);
            let within = |p| side(a, b, p) >= 0.0 && side(b, c, p) >= 0.0 && side(c, a, p) >= 0.0;
            n == 3 || side(a, b, c) > 1e-6 && (0..n - 3).all(|m| !within(outline[left[(k + 2 + m) % n]]))
        });
        let k = ear.expect("an outline has an ear");
        let [a, b, c] = [left[(k + n - 1) % n], left[k], left[(k + 1) % n]];
        out.extend([at(a, depth), at(b, depth), at(c, depth), at(a, 0.0), at(c, 0.0), at(b, 0.0)]);
        left.remove(k);
    }
    for i in 0..outline.len() {
        let j = (i + 1) % outline.len();
        quad(&mut out, [at(i, 0.0), at(j, 0.0), at(j, depth), at(i, depth)]);
    }
    out
}

fn l_shape() -> Triangles {
    prism(&[(0.0, 0.0), (4.0, 0.0), (4.0, 1.0), (1.0, 1.0), (1.0, 5.0), (0.0, 5.0)], 2.0)
}

/// A floor plate with a hole that a slit leads to.
fn plate() -> Triangles {
    let inner = [(0.0, 5.0), (0.0, 2.0), (2.0, 2.0), (2.0, -2.0), (-2.0, -2.0), (-2.0, 2.0), (-0.5, 2.0), (-0.5, 5.0)];
    prism(&[&[(-5.0, -5.0), (5.0, -5.0), (5.0, 5.0)][..], &inner, &[(-5.0, 5.0)]].concat(), 0.1)
}

fn star() -> Triangles {
    let at = |i: usize| {
        let (r, turn) = (if i % 2 == 0 { 5.0 } else { 2.0 }, PI * i as f64 / 5.0 + 0.1);
        ((r * turn.cos()) as f32, (r * turn.sin()) as f32)
    };
    prism(&(0..10).map(at).collect::<Vec<_>>(), 1.5)
}

fn comb() -> Triangles {
    let mut outline = vec![(0.0, 0.0), (24.0, 0.0)];
    for i in 0..12 {
        let (x, tip) = ((24 - 2 * i) as f32, (5 + i % 3) as f32);
        outline.extend([(x, 1.0), (x, tip), (x - 1.0, tip), (x - 1.0, 1.0)]);
    }
    outline.push((0.0, 1.0));
    prism(&outline, 2.0)
}

fn table() -> Triangles {
    let mut out = cuboid([-4.0, 3.0, -3.0], [4.0, 3.5, 3.0], &[]);
    for (x, z) in [(-3.6, -2.6), (-3.6, 2.2), (3.2, -2.6), (3.2, 2.2)] {
        out.extend(cuboid([x, 0.0, z], [x + 0.4, 3.0, z + 0.4], &[]));
    }
    out
}

fn torus() -> Triangles {
    let at = |i: usize, j: usize| {
        let (a, b) = (TAU * (i % 24) as f64 / 24.0, TAU * (j % 12) as f64 / 12.0);
        let r = 4.0 + 1.2 * b.cos();
        DVec3::new(r * a.cos(), r * a.sin(), 1.2 * b.sin()).as_vec3()
    };
    let mut out = Vec::new();
    for i in 0..24 {
        for j in 0..12 {
            quad(&mut out, [at(i, j), at(i + 1, j), at(i + 1, j + 1), at(i, j + 1)]);
        }
    }
    out
}

/// A bent surface without thickness.
fn sheet() -> Triangles {
    let mut out = Vec::new();
    for i in 0..8 {
        let [a, b] = [i, i + 1].map(|i| -2.0 + 0.5 * i as f32);
        let at = |x: f32, z: f32| Vec3::new(x, 0.3 * x * x, z);
        quad(&mut out, [at(a, -2.0), at(a, 2.0), at(b, 2.0), at(b, -2.0)]);
    }
    out
}

/// A block with a surface standing on it.
fn fin() -> Triangles {
    let mut out = cuboid([-2.0, 0.0, -2.0], [2.0, 1.0, 2.0], &[]);
    quad(&mut out, [Vec3::new(0.0, 1.0, -2.0), Vec3::new(0.0, 1.0, 2.0), Vec3::new(0.0, 3.0, 2.0), Vec3::new(0.0, 3.0, -2.0)]);
    out
}

fn split_within(points: &[Vec3], steps: u64) -> Result<Split, Unsplit> {
    let triangles: Vec<[u32; 3]> = (0..points.len() as u32 / 3).map(|t| [0, 1, 2].map(|k| 3 * t + k)).collect();
    Split::new(points, &triangles, &Work::new(steps, &|| false))
}

fn split(points: &[Vec3]) -> Split {
    split_within(points, u64::MAX).expect("it has a surface")
}

/// The volumes from large to small.
fn volumes(pieces: &[Piece]) -> Vec<f32> {
    let mut all: Vec<f32> = pieces.iter().map(|p| volume_and_area(&p.points, &p.triangles).0).collect();
    all.sort_by(|a, b| b.total_cmp(a));
    all
}

/// With corners rounded as in the recorded ones: symmetric meshes hang on it.
fn rounded(mesh: &[Vec3]) -> impl Iterator<Item = Vec3> + Clone + '_ {
    mesh.iter().map(|p| ((p.as_dvec3() * 1e5).round() / 1e5).as_vec3())
}

/// The mesh stretched so that its longest side is `longest`.
fn sized(mesh: &[Vec3], longest: f32) -> Triangles {
    let mesh = rounded(mesh);
    let (lo, hi) = mesh.clone().fold((Vec3::MAX, Vec3::MIN), |(lo, hi), p| (lo.min(p), hi.max(p)));
    let scale = longest / (hi - lo).max_element();
    mesh.map(|p| p * scale).collect()
}

/// Of a sword, a room, a table, a ring and an L.
#[test]
fn a_precision_leaves_as_many_pieces_as_in_studio() {
    for (full, at_eighths) in [
        (32, [1, 1, 1, 3, 5, 9, 14, 22, 32]),
        (8, [1, 1, 1, 1, 2, 3, 4, 6, 8]),
        (3, [1, 1, 1, 1, 1, 1, 2, 2, 3]),
        (4, [1, 1, 1, 1, 1, 2, 2, 3, 4]),
        (2, [1, 1, 1, 1, 1, 1, 1, 2, 2]),
    ] {
        let steps: [f32; 9] = std::array::from_fn(|i| (i as f32 / 8.0 * 255.0).round() / 255.0);
        assert_eq!(steps.map(|p| full - merges_at(p, full - 1)), at_eighths, "{full}");
    }
    assert_eq!([0.5, 0.75].map(|p| 96 - merges_at(p, 95)), [13, 41]);
}

/// The precision (0 to 255) a part of a size starts with, and its pieces.
#[test]
fn parts_start_with_studios_precision_and_pieces() {
    #[rustfmt::skip]
    let recorded: [(&str, Triangles, f32, f32, &[f32]); 14] = [
        ("l", l_shape(), 5.0, 255.0, &[8.999979, 7.0]),
        ("l", l_shape(), 60.0, 255.0, &[15551.964, 12096.0]),
        ("plate", plate(), 8.0, 202.0, &[5.12, 0.5376, 0.4608]),
        ("plate", plate(), 60.0, 255.0, &[453.6, 453.6, 453.6, 226.8, 194.4]),
        ("star", star(), 8.0, 232.0, &[13.44337, 5.32705, 5.32704, 5.32704]),
        ("star", star(), 500.0, 255.0, &[1300551.0, 1300549.0, 1300546.8, 1300546.0, 1300545.9]),
        ("comb", comb(), 8.0, 161.0, &[8.296296, 2.0925972, 1.3518518, 0.4629632]),
        ("comb", comb(), 24.0, 190.0, &[244.0, 56.5, 12.5, 12.5, 10.5, 8.5]),
        ("comb", comb(), 60.0, 248.0, &[2671.873, 195.313, 195.3126, 195.3125, 195.3125, 164.063, 164.0625, 164.0625, 140.625, 132.8128, 132.8125, 132.8125]),
        ("table", table(), 8.0, 255.0, &[24.0, 0.48, 0.48, 0.48, 0.48]),
        ("torus", torus(), 8.0, 172.0, &[9.039047, 9.039047, 9.039047, 9.039047, 4.164797, 4.164796, 4.164795, 4.164792]),
        ("open box", cuboid([-2.0; 3], [2.0; 3], &[3]), 4.0, 255.0, &[64.0]),
        ("fin", fin(), 4.0, 161.0, &[16.0, 0.0]),
        ("sheet", sheet(), 8.0, 105.0, &[4.8, 4.8, 1.2]),
    ];
    for (name, mesh, size, byte, want) in recorded {
        let split = split(&sized(&mesh, size));
        let precision = split.automatic_precision(size);
        let got = volumes(&split.pieces(precision));
        assert_eq!((precision * 255.0).round(), byte, "{name} at {size}: {got:?}");
        assert_eq!(got.len(), want.len(), "{name} at {size}: {got:?}");
        assert!(got.iter().zip(want).all(|(a, b)| (a - b).abs() < 1e-3 * want[0]), "{name} at {size}: {got:?}");
    }
}

/// The counts at precision 1 are Studio's.
#[test]
fn a_mesh_is_split_and_merged_to_one() {
    let of = |mesh: &[Vec3], precisions: &[f32]| precisions.iter().map(|p| split(mesh).pieces(*p).len()).collect::<Vec<_>>();
    // Thirteen in all, and at 1/2 and 0 what the cube leaves of them.
    assert_eq!(of(&comb(), &[1.0, 0.5, 0.0]), [13, 2, 1]);
    assert_eq!(of(&sized(&torus(), 500.0), &[1.0, 0.0]), [24, 1]);
    assert_eq!(of(&sized(&sheet(), 500.0), &[1.0]), [30]);
    assert_eq!(of(&sized(&fin(), 500.0), &[1.0]), [5]);
    // At 0 it is the hull of the mesh.
    let hull = &split(&star()).pieces(0.0)[0];
    assert_eq!(hull.points.len(), 10);
}

/// Every edge of a piece has a triangle on both sides, flat pieces too.
#[test]
fn pieces_are_closed() {
    for mesh in [comb(), torus(), sheet(), fin()] {
        for piece in split(&mesh).pieces(1.0) {
            let mut edges: Vec<[u32; 2]> = piece.triangles.iter().flat_map(|&[a, b, c]| [[a, b], [b, c], [c, a]]).collect();
            edges.sort_unstable();
            assert!(edges.windows(2).all(|w| w[0] != w[1]) && edges.iter().all(|&[a, b]| edges.binary_search(&[b, a]).is_ok()));
        }
    }
}

#[test]
fn any_number_of_threads_gives_the_same_pieces() {
    let all = |threads: usize| {
        ThreadPoolBuilder::new().num_threads(threads).build().unwrap().install(|| {
            let halved = halved(&toothed_slab()).into_iter().map(|p| (p.points, p.triangles)).collect::<Vec<_>>();
            let split = [comb(), torus(), sheet()].map(|mesh| {
                let split = split(&mesh);
                [1.0, 0.7, 0.3].map(|p| split.pieces(p).into_iter().map(|p| (p.points, p.triangles)).collect::<Vec<_>>())
            });
            let cut = [comb(), torus(), sheet()].map(|mesh| cut(&mesh).into_iter().map(|p| (p.points, p.triangles)).collect::<Vec<_>>());
            let merged = [comb(), torus(), sheet()].map(|mesh| merged(&mesh).into_iter().map(|p| (p.points, p.triangles)).collect::<Vec<_>>());
            (halved, cut, split, merged)
        })
    };
    let one = all(1);
    assert_eq!(one, all(1));
    assert_eq!(one, all(7));
}

/// A slab with 16 teeth through it, 6 to 8 high in turn.
fn toothed_slab() -> Triangles {
    let teeth = (0..16).map(|i| (2.0 * i as f32 - 16.0, 3.0 + (i % 3) as f32 * 0.5));
    let mut outline = vec![(-17.0, -3.5)];
    for (x, top) in teeth.clone().filter(|t| t.1 == 4.0) {
        outline.extend([(x, -3.5), (x, -top), (x + 1.0, -top), (x + 1.0, -3.5)]);
    }
    outline.extend([(17.0, -3.5), (17.0, -2.5)]);
    for (x, top) in teeth.rev() {
        outline.extend([(x + 1.0, -2.5), (x + 1.0, top), (x, top), (x, -2.5)]);
    }
    outline.push((-17.0, -2.5));
    prism(&outline, 4.0)
}

fn halved(points: &[Vec3]) -> Vec<Piece> {
    halves::split(points, &Work::new(u64::MAX, &|| false)).expect("it has a surface")
}

/// Unions at Default.
#[test]
fn unions_are_halved_into_studios_pieces() {
    let boxes: Vec<_> = halved(&l_shape()).iter().map(Piece::bounds).collect();
    let recorded = [([0.0, 0.0], [2.0, 1.25]), ([2.0, 0.0], [4.0, 1.0]), ([0.0, 1.25], [1.0, 2.5]), ([0.0, 2.5], [1.0, 5.0])];
    assert_eq!(boxes, recorded.map(|(lo, hi)| (Vec3::new(lo[0], lo[1], 0.0), Vec3::new(hi[0], hi[1], 2.0))));

    // Some of its faces lie in a cut, and some cuts part it.
    let pieces = halved(&toothed_slab());
    assert_eq!(pieces.len(), 46);
    let volumes = volumes(&pieces);
    assert!((volumes.iter().sum::<f32>() - 629.5).abs() < 1e-2, "{volumes:?}");
}

fn cut(points: &[Vec3]) -> Vec<Piece> {
    shells::split(points, &Work::new(u64::MAX, &|| false)).expect("it has a surface")
}

/// MeshParts at Default.
#[test]
fn meshes_are_cut_into_studios_pieces() {
    let recorded = [
        ("cube", cuboid([-1.0, -2.0, -3.0], [1.0, 2.0, 3.0], &[]), 1, 0, 48.0),
        ("open box", cuboid([-2.0; 3], [2.0; 3], &[3]), 1, 0, 64.0),
        ("l", l_shape(), 8, 0, 15.25),
        ("plate", plate(), 23, 0, 8.5119),
        ("star", star(), 15, 0, 47.2189),
        ("comb", comb(), 55, 0, 197.493),
        ("table", table(), 20, 0, 28.7195),
        ("torus", torus(), 20, 0, 111.3207),
        ("sheet", sheet(), 11, 0, 0.6003),
        ("fin", fin(), 5, 2, 16.9998),
    ];
    for (name, mesh, solid, flat, volume) in recorded {
        let pieces = cut(&rounded(&mesh).collect::<Vec<_>>());
        let volumes = volumes(&pieces);
        let thin = volumes.iter().filter(|v| **v == 0.0).count();
        assert_eq!((volumes.len() - thin, thin), (solid, flat), "{name}: {volumes:?}");
        let sum = volumes.iter().sum::<f32>();
        assert!((sum - volume).abs() < 1e-4 * volume, "{name}: {sum}");
    }

    // Where the grid of a piece's hull has no step at a height of 1, the corner
    // is a step lower.
    let mut corners: Vec<[f32; 3]> = cut(&l_shape())[4].points.iter().map(|p| p.to_array()).collect();
    corners.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let low = 0.999_902_13;
    #[rustfmt::skip]
    let recorded = [
        [1.0, 0.625, 2.0], [1.0, low, 1.0], [1.0, 1.25, 1.0], [1.0, 1.25, 2.0],
        [2.0, 0.625, 2.0], [2.0, low, 1.0], [2.0, low, 2.0],
    ];
    assert_eq!(corners, recorded);
}

fn merged(points: &[Vec3]) -> Vec<Piece> {
    hacd::split(points, &Work::new(u64::MAX, &|| false)).expect("it has a surface")
}

/// PreciseConvexDecomposition. The ring has enough triangles to be merged in
/// groups first; the table's sides and the fin stay flat.
#[test]
fn meshes_are_merged_into_studios_pieces() {
    let recorded = [
        ("cube", cuboid([-1.0, -2.0, -3.0], [1.0, 2.0, 3.0], &[]), 1, 0, 48.0),
        ("open box", cuboid([-2.0; 3], [2.0; 3], &[3]), 1, 0, 64.0),
        ("l", l_shape(), 2, 0, 16.0),
        ("plate", plate(), 5, 0, 8.25),
        ("star", star(), 5, 0, 44.0839),
        ("comb", comb(), 13, 0, 168.0),
        ("table", table(), 5, 20, 12.96),
        ("torus", torus(), 28, 0, 232.2755),
        ("sheet", sheet(), 0, 8, 0.0),
        ("fin", fin(), 1, 1, 16.0),
    ];
    for (name, mesh, solid, flat, volume) in recorded {
        let volumes = volumes(&merged(&rounded(&mesh).collect::<Vec<_>>()));
        let thin = volumes.iter().filter(|v| **v < 1e-6).count();
        assert_eq!((volumes.len() - thin, thin), (solid, flat), "{name}: {volumes:?}");
        let sum = volumes.iter().sum::<f32>();
        assert!((sum - volume).abs() <= 1e-4 * volume.max(1e-3), "{name}: {sum}");
    }

    // A triangle by itself is a piece, unless the part is so small that it is
    // no more than a point or a line.
    let triangle = [Vec3::ZERO, Vec3::X, Vec3::Y];
    assert_eq!(merged(&triangle).len(), 1);
    let small = triangle.map(|p| p * 0.1);
    assert_eq!(hacd::split(&small, &Work::new(u64::MAX, &|| false)).err(), Some(Unsplit::NoSurface));
}

/// The hull of points on a grid: closed, and around all of them but for a step.
#[test]
fn hulls_on_the_grid_are_closed_and_hold_their_points() {
    let mut seed = 1u32;
    let mut random = move |most: u32| {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        ((seed >> 8) % most) as f32
    };
    // From many points in few places, in line and in one plane, to few in many.
    for places in [3, 4, 6, 50, 1000] {
        for count in [8, 30, 200] {
            let points: Vec<Vec3> = (0..count).map(|_| Vec3::new(random(places), random(places), random(places))).collect();
            let hull = whole::hull(&points).unwrap();
            let mut edges: Vec<[u32; 2]> = hull.triangles.iter().flat_map(|&[a, b, c]| [[a, b], [b, c], [c, a]]).collect();
            edges.sort_unstable();
            assert!(edges.windows(2).all(|w| w[0] != w[1]) && edges.iter().all(|&[a, b]| edges.binary_search(&[b, a]).is_ok()));
            let step = 2e-4 * places as f32;
            for t in &hull.triangles {
                let [a, b, c] = t.map(|i| hull.points[i as usize]);
                let normal = (b - a).cross(c - a);
                // (A narrow one can lean by more than its corners moved.)
                if normal.length() > 0.1 * (b - a).length().max((c - a).length()) {
                    let above = points.iter().map(|p| (*p - a).dot(normal.normalize())).fold(f32::MIN, f32::max);
                    assert!(above < 20.0 * step, "{above} at {places}, {count}");
                }
            }
        }
    }
    let square = [Vec3::ZERO, Vec3::X, Vec3::Y, Vec3::X + Vec3::Y];
    assert_eq!(whole::hull(&square).unwrap().triangles.len(), 4);
    assert!(whole::hull(&[Vec3::ZERO, Vec3::X, Vec3::X * 2.0]).is_none());
}

/// What the hulls of a union fill in stays within its bounds.
#[test]
fn halves_fill_in_little_and_are_not_many() {
    let shell: Triangles = cuboid([-3.0; 3], [3.0; 3], &[]).into_iter().rev().collect();
    let hollow = [cuboid([-4.0; 3], [4.0; 3], &[]), shell].concat();
    let apart = [cuboid([0.0; 3], [1.0; 3], &[]), cuboid([5.0, 0.0, 0.0], [6.0, 1.0, 1.0], &[])].concat();
    for (mesh, volume, count) in [(hollow, 512.0 - 216.0, 2..=256), (apart, 2.0, 2..=2), (torus(), 111.0, 2..=256), (cuboid([0.0; 3], [2.0; 3], &[]), 8.0, 1..=1)] {
        let volumes = volumes(&halved(&mesh));
        assert!(count.contains(&volumes.len()), "{}", volumes.len());
        let filled = volumes.iter().sum::<f32>() / volume;
        assert!(filled > 0.99 && filled < 1.21, "{filled} of {volume}");
    }
}

/// Mesh files come from anyone.
#[test]
fn broken_meshes_end_without_a_panic() {
    let mut seed = 1u32;
    let mut random = move || {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (seed >> 8) as f32 / (1 << 23) as f32 - 1.0
    };
    let mut point = || Vec3::new(random(), random(), random());
    let cube = cuboid([-1.0; 3], [1.0; 3], &[]);
    let soup: Triangles = (0..120).map(|_| point()).collect();
    let fan: Triangles = (0..80).flat_map(|_| [Vec3::ZERO, point(), point()]).collect();
    let mut dust = Triangles::new();
    for _ in 0..200 {
        let near = point();
        dust.extend((0..3).map(|_| near + point() * 1e-3));
    }
    for mesh in [&soup, &fan, &dust] {
        // (What it makes of them is not the point, only that it is usable.)
        if let Ok(split) = split_within(mesh, 1_000_000_000) {
            for precision in [1.0, 0.5, 0.0, f32::NAN] {
                assert!(split.pieces(precision).iter().flat_map(|p| &p.points).all(|p| p.is_finite()));
            }
        }
        if let Ok(pieces) = halves::split(mesh, &Work::new(1_000_000_000, &|| false)) {
            assert!(pieces.len() <= 256 && pieces.iter().flat_map(|p| &p.points).all(|p| p.is_finite()));
        }
        let pieces = cut(mesh);
        assert!(pieces.len() <= 64 && pieces.iter().flat_map(|p| &p.points).all(|p| p.is_finite()));
        if let Ok(pieces) = hacd::split(mesh, &Work::new(1_000_000_000, &|| false)) {
            assert!(pieces.len() <= mesh.len() / 3 && pieces.iter().flat_map(|p| &p.points).all(|p| p.is_finite()));
        }
    }
    let twice = [&cube[..], &cube[..]].concat();
    let inside_out: Triangles = cube.as_chunks::<3>().0.iter().flat_map(|&[a, b, c]| [a, c, b]).collect();
    for (mesh, most) in [(twice, 1), (inside_out, 64), (sized(&cube, 1e-6), 1), (sized(&cube, 1e18), 64)] {
        let _ = split_within(&mesh, 1_000_000_000);
        let _ = halves::split(&mesh, &Work::new(1_000_000_000, &|| false));
        assert!(cut(&mesh).len() <= most);
        let _ = hacd::split(&mesh, &Work::new(1_000_000_000, &|| false));
    }
    let no_surface: [Triangles; 8] = [
        vec![],
        vec![Vec3::ONE; 3],
        vec![Vec3::ONE; 300],
        vec![Vec3::ZERO, Vec3::X, Vec3::X * 2.0],
        cube.iter().map(|p| *p * f32::NAN).collect(),
        cube.iter().map(|p| *p * f32::INFINITY).collect(),
        cube.iter().map(|p| *p * 3e38).collect(),
        cube.iter().map(|p| *p * 1e-44).collect(),
    ];
    for (i, mesh) in no_surface.iter().enumerate() {
        assert!(split_within(mesh, u64::MAX).map_or(true, |s| s.pieces(1.0).is_empty()), "{i}");
        let _ = halves::split(mesh, &Work::new(u64::MAX, &|| false));
        let _ = shells::split(mesh, &Work::new(u64::MAX, &|| false));
        let _ = hacd::split(mesh, &Work::new(u64::MAX, &|| false));
    }
}

#[test]
fn work_has_a_bound_and_can_be_stopped() {
    let mesh = torus();
    let most = Work::new(u64::MAX, &|| false);
    let triangles: Vec<[u32; 3]> = (0..mesh.len() as u32 / 3).map(|t| [0, 1, 2].map(|k| 3 * t + k)).collect();
    assert!(Split::new(&mesh, &triangles, &most).is_ok());
    let used = u64::MAX - most.left();
    assert!(split_within(&mesh, used).is_ok());
    assert_eq!(split_within(&mesh, used - 1).err(), Some(Unsplit::TooMuchWork));
    for after in [0, 1, 100, 1000] {
        let asked = AtomicU64::new(0);
        let stop = || asked.fetch_add(1, Ordering::Relaxed) >= after;
        assert_eq!(Split::new(&mesh, &triangles, &Work::new(u64::MAX, &stop)).err(), Some(Unsplit::Stopped));
    }
    let slab = toothed_slab();
    assert_eq!(halves::split(&slab, &Work::new(100_000, &|| false)).err(), Some(Unsplit::TooMuchWork));
    assert_eq!(halves::split(&slab, &Work::new(u64::MAX, &|| true)).err(), Some(Unsplit::Stopped));

    for split in [shells::split, hacd::split] {
        let most = Work::new(u64::MAX, &|| false);
        assert!(split(&mesh, &most).is_ok());
        let used = u64::MAX - most.left();
        assert!(split(&mesh, &Work::new(used, &|| false)).is_ok());
        assert_eq!(split(&mesh, &Work::new(used - 1, &|| false)).err(), Some(Unsplit::TooMuchWork));
        assert_eq!(split(&mesh, &Work::new(u64::MAX, &|| true)).err(), Some(Unsplit::Stopped));
    }
}
