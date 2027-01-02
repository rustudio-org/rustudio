use crate::math::Real;
#[cfg(feature = "dim2")]
use crate::query;
use crate::query::gjk::{self, CsoPoint, VoronoiSimplex};
use crate::query::{Ray, RayCast, RayIntersection};
#[cfg(all(feature = "alloc", feature = "dim2"))]
use crate::shape::ConvexPolygon;
#[cfg(all(feature = "alloc", feature = "dim3"))]
use crate::shape::ConvexPolyhedron;
#[cfg(feature = "dim3")]
use crate::shape::{Cone, Cylinder};
use crate::shape::{FeatureId, Segment, SupportMap};

use num::Zero;

/// Cast a ray on a shape using the GJK algorithm.
pub fn local_ray_intersection_with_support_map_with_params<G: ?Sized + SupportMap>(
    shape: &G,
    simplex: &mut VoronoiSimplex,
    ray: &Ray,
    max_time_of_impact: Real,
    solid: bool,
) -> Option<RayIntersection> {
    let supp = shape.local_support_point(-ray.dir);
    simplex.reset(CsoPoint::single_point(supp - ray.origin));

    let inter = gjk::cast_local_ray(shape, simplex, ray, max_time_of_impact);

    if !solid {
        inter.and_then(|(time_of_impact, normal)| {
            if time_of_impact.is_zero() {
                // the ray is inside of the shape.
                let ndir = ray.dir.normalize();
                let supp = shape.local_support_point(ndir);
                let eps: Real = 0.001;
                let shift = (supp - ray.origin).dot(ndir) + eps;
                let new_ray = Ray::new(ray.origin + ndir * shift, -ray.dir);

                // TODO: replace by? : simplex.translate_by(&(ray.origin - new_ray.origin));
                simplex.reset(CsoPoint::single_point(supp - new_ray.origin));

                gjk::cast_local_ray(shape, simplex, &new_ray, shift + eps).and_then(
                    |(time_of_impact, outward_normal)| {
                        let time_of_impact = shift - time_of_impact;
                        if time_of_impact <= max_time_of_impact {
                            Some(RayIntersection::new(
                                time_of_impact,
                                -outward_normal,
                                FeatureId::Unknown,
                            ))
                        } else {
                            None
                        }
                    },
                )
            } else {
                Some(RayIntersection::new(
                    time_of_impact,
                    normal,
                    FeatureId::Unknown,
                ))
            }
        })
    } else {
        inter.map(|(time_of_impact, normal)| {
            RayIntersection::new(time_of_impact, normal, FeatureId::Unknown)
        })
    }
}

#[cfg(feature = "dim3")]
impl RayCast for Cylinder {
    fn cast_local_ray_and_get_normal(
        &self,
        ray: &Ray,
        max_time_of_impact: Real,
        solid: bool,
    ) -> Option<RayIntersection> {
        local_ray_intersection_with_support_map_with_params(
            self,
            &mut VoronoiSimplex::new(),
            ray,
            max_time_of_impact,
            solid,
        )
    }
}

#[cfg(feature = "dim3")]
impl RayCast for Cone {
    fn cast_local_ray_and_get_normal(
        &self,
        ray: &Ray,
        max_time_of_impact: Real,
        solid: bool,
    ) -> Option<RayIntersection> {
        local_ray_intersection_with_support_map_with_params(
            self,
            &mut VoronoiSimplex::new(),
            ray,
            max_time_of_impact,
            solid,
        )
    }
}

// rustudio: the ray against the hull's own triangles, not the GJK cast. That one
// stops within a tolerance of an edge and gives the last plane it tried: a ray
// up to 0.05 past a wedge's top edge hit, with a normal of its own direction,
// and one onto the slope could miss.
//
// Each triangle is seen along the ray (sheared so the ray is an axis), where the
// ray hits it when it is on the inner side of its three edges. Two triangles get
// the exact opposite value for the edge they share, so no ray slips between them.
#[cfg(feature = "dim3")]
#[cfg(feature = "alloc")]
impl RayCast for ConvexPolyhedron {
    fn cast_local_ray_and_get_normal(
        &self,
        ray: &Ray,
        max_time_of_impact: Real,
        solid: bool,
    ) -> Option<RayIntersection> {
        let d = ray.dir;
        let axis = if d.x.abs() >= d.y.abs() && d.x.abs() >= d.z.abs() {
            0
        } else if d.y.abs() >= d.z.abs() {
            1
        } else {
            2
        };
        if d[axis].is_zero() {
            return None;
        }
        let (u, v) = ((axis + 1) % 3, (axis + 2) % 3);
        let along = 1.0 / d[axis];
        let (shear_u, shear_v) = (d[u] * along, d[v] * along);
        // Seen against the axis, the triangles turn the other way.
        let facing = along.signum();
        let points = self.points();
        let sheared = |i: u32| {
            let p = points[i as usize] - ray.origin;
            (p[u] - shear_u * p[axis], p[v] - shear_v * p[axis], p[axis] * along)
        };

        // The triangles the ray goes in and out by, and where.
        let mut enter: Option<(Real, &[u32; 3])> = None;
        let mut exit: Option<(Real, &[u32; 3])> = None;
        for t in self.triangles() {
            let (a, b, c) = (sheared(t[0]), sheared(t[1]), sheared(t[2]));
            let ea = b.0 * c.1 - b.1 * c.0;
            let eb = c.0 * a.1 - c.1 * a.0;
            let ec = a.0 * b.1 - a.1 * b.0;
            if (ea < 0.0 || eb < 0.0 || ec < 0.0) && (ea > 0.0 || eb > 0.0 || ec > 0.0) {
                continue;
            }
            let area = ea + eb + ec;
            if area.is_zero() {
                continue;
            }
            let toi = (ea * a.2 + eb * b.2 + ec * c.2) / area;
            if area * facing < 0.0 {
                if enter.is_none_or(|(best, _)| toi < best) {
                    enter = Some((toi, t));
                }
            } else if exit.is_none_or(|(best, _)| toi > best) {
                exit = Some((toi, t));
            }
        }

        // The triangle's normal, on the side the ray comes from.
        let hit = |toi: Real, t: &[u32; 3]| {
            let [a, b, c] = t.map(|i| points[i as usize]);
            let n = (b - a).cross(c - a).normalize_or_zero();
            let n = if n.dot(d) > 0.0 { -n } else { n };
            (toi <= max_time_of_impact).then(|| RayIntersection::new(toi, n, FeatureId::Unknown))
        };
        match (enter, exit) {
            (Some((toi, t)), _) if toi >= 0.0 => hit(toi, t),
            // From inside.
            (_, Some((toi, t))) if toi >= 0.0 => {
                if solid {
                    Some(RayIntersection::new(0.0, -d.normalize(), FeatureId::Unknown))
                } else {
                    hit(toi, t)
                }
            }
            _ => None,
        }
    }
}

#[cfg(feature = "dim2")]
#[cfg(feature = "alloc")]
impl RayCast for ConvexPolygon {
    fn cast_local_ray_and_get_normal(
        &self,
        ray: &Ray,
        max_time_of_impact: Real,
        solid: bool,
    ) -> Option<RayIntersection> {
        local_ray_intersection_with_support_map_with_params(
            self,
            &mut VoronoiSimplex::new(),
            ray,
            max_time_of_impact,
            solid,
        )
    }
}

#[allow(unused_variables)]
impl RayCast for Segment {
    fn cast_local_ray_and_get_normal(
        &self,
        ray: &Ray,
        max_time_of_impact: Real,
        solid: bool,
    ) -> Option<RayIntersection> {
        #[cfg(feature = "dim2")]
        {
            use crate::math::Vector;

            let seg_dir = self.scaled_direction();
            let (s, t, parallel) = query::details::closest_points_line_line_parameters_eps(
                ray.origin,
                ray.dir,
                self.a,
                seg_dir,
                crate::math::DEFAULT_EPSILON,
            );

            if parallel {
                // The lines are parallel, we have to distinguish
                // the case where there is no intersection at all
                // from the case where the line are collinear.
                let dpos = self.a - ray.origin;
                let normal = self.normal().unwrap_or(Vector::ZERO);

                if dpos.dot(normal).abs() < crate::math::DEFAULT_EPSILON {
                    // The rays and the segment are collinear.
                    let dist1 = dpos.dot(ray.dir);
                    let dist2 = dist1 + seg_dir.dot(ray.dir);

                    match (dist1 >= 0.0, dist2 >= 0.0) {
                        (true, true) => {
                            let time_of_impact = dist1.min(dist2) / ray.dir.length_squared();
                            if time_of_impact > max_time_of_impact {
                                None
                            } else if dist1 <= dist2 {
                                Some(RayIntersection::new(
                                    time_of_impact,
                                    normal,
                                    FeatureId::Vertex(0),
                                ))
                            } else {
                                Some(RayIntersection::new(
                                    dist2 / ray.dir.length_squared(),
                                    normal,
                                    FeatureId::Vertex(1),
                                ))
                            }
                        }
                        (true, false) | (false, true) => {
                            // The ray origin lies on the segment.
                            Some(RayIntersection::new(0.0, normal, FeatureId::Face(0)))
                        }
                        (false, false) => {
                            // The segment is behind the ray.
                            None
                        }
                    }
                } else {
                    // The rays never intersect.
                    None
                }
            } else if s >= 0.0 && s <= max_time_of_impact && t >= 0.0 && t <= 1.0 {
                let normal = self.normal().unwrap_or(Vector::ZERO);

                let dot = normal.dot(ray.dir);
                if dot > 0.0 {
                    Some(RayIntersection::new(s, -normal, FeatureId::Face(1)))
                } else if dot < 0.0 {
                    Some(RayIntersection::new(s, normal, FeatureId::Face(0)))
                } else {
                    // dot == 0 happens when lines are parallel, which is normally handled before,
                    // but this may happen if segment is zero length, as the ray is not considered parallel.
                    None
                }
            } else {
                // The closest points are outside of
                // the ray or segment bounds.
                None
            }
        }
        #[cfg(feature = "dim3")]
        {
            // XXX: implement an analytic solution for 3D too.
            local_ray_intersection_with_support_map_with_params(
                self,
                &mut VoronoiSimplex::new(),
                ray,
                max_time_of_impact,
                solid,
            )
        }
    }
}
