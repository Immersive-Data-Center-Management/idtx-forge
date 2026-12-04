//! FR-010 primitive fidelity. 64 azimuth × 32 polar subdivisions give an
//! inscribed convex surface within 0.25% of the largest scaled radial dimension
//! (plus floating-point error). No collision margin or hull rounding is added.
//! Exact cuboids and circular cylinders/cones retain analytic representations.

use glam::Vec3;
use rapier3d::prelude::*;
use crate::{Axis, PhysicsShape};

pub const RELATIVE_SURFACE_TOLERANCE: f32 = 0.0025;
pub const ABSOLUTE_SURFACE_TOLERANCE_METERS: f32 = 0.00001;
pub const MAX_ASPECT_RATIO: f32 = 1000.0;
pub const MAX_CACHED_SHAPES: usize = 64;
const AZIMUTH: u32 = 64;
const POLAR: u32 = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum ScaleError { NonFinite = 1, Degenerate = 2, Reflection = 3, Shear = 4, AspectRatio = 5, Unsupported = 6 }

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Primitive {
    Sphere { radius: f32 },
    Cylinder { radius: f32, half_height: f32, axis: Axis },
    Cone { radius: f32, half_height: f32, axis: Axis },
    Capsule { radius: f32, half_height: f32, axis: Axis },
}

fn validate(scale: Vec3) -> Result<(), ScaleError> {
    if !scale.is_finite() { return Err(ScaleError::NonFinite); }
    if scale.min_element() < 0.0 { return Err(ScaleError::Reflection); }
    if scale.min_element() <= 1e-6 { return Err(ScaleError::Degenerate); }
    if scale.max_element() / scale.min_element() > MAX_ASPECT_RATIO { return Err(ScaleError::AspectRatio); }
    Ok(())
}
fn radial(scale: Vec3, axis: Axis) -> (f32, f32, f32) {
    match axis { Axis::X => (scale.y, scale.z, scale.x), Axis::Y => (scale.x, scale.z, scale.y), Axis::Z => (scale.x, scale.y, scale.z) }
}

pub fn scale_shape(shape: PhysicsShape, scale: Vec3) -> Result<PhysicsShape, ScaleError> {
    validate(scale)?;
    let dimensions = match &shape {
        PhysicsShape::Sphere { radius } => Vec3::splat(*radius),
        PhysicsShape::Cuboid { half_extents } => *half_extents,
        PhysicsShape::Cylinder { radius, half_height, .. } | PhysicsShape::Cone { radius, half_height, .. }
        | PhysicsShape::Capsule { radius, half_height, .. } => Vec3::new(*radius, *half_height, *radius),
        _ => Vec3::ONE,
    };
    if !dimensions.is_finite() { return Err(ScaleError::NonFinite); }
    if dimensions.min_element() <= 0.0 { return Err(ScaleError::Degenerate); }
    if !(dimensions.max_element() * scale.max_element()).is_finite() { return Err(ScaleError::NonFinite); }
    let uniform = scale.x == scale.y && scale.y == scale.z;
    Ok(match shape {
        PhysicsShape::Cuboid { half_extents } => PhysicsShape::Cuboid { half_extents: half_extents * scale },
        PhysicsShape::Sphere { radius } if uniform => PhysicsShape::Sphere { radius: radius * scale.x },
        PhysicsShape::Sphere { radius } => PhysicsShape::ScaledPrimitive { primitive: Primitive::Sphere { radius }, scale },
        PhysicsShape::Cylinder { radius, half_height, axis } => {
            let (a, b, h) = radial(scale, axis);
            if a == b { PhysicsShape::Cylinder { radius: radius * a, half_height: half_height * h, axis } }
            else { PhysicsShape::ScaledPrimitive { primitive: Primitive::Cylinder { radius, half_height, axis }, scale } }
        }
        PhysicsShape::Cone { radius, half_height, axis } => {
            let (a, b, h) = radial(scale, axis);
            if a == b { PhysicsShape::Cone { radius: radius * a, half_height: half_height * h, axis } }
            else { PhysicsShape::ScaledPrimitive { primitive: Primitive::Cone { radius, half_height, axis }, scale } }
        }
        PhysicsShape::Capsule { radius, half_height, axis } if uniform => PhysicsShape::Capsule {
            radius: radius * scale.x, half_height: half_height * scale.x, axis },
        PhysicsShape::Capsule { radius, half_height, axis } => PhysicsShape::ScaledPrimitive {
            primitive: Primitive::Capsule { radius, half_height, axis }, scale },
        PhysicsShape::ScaledPrimitive { primitive, scale: prior } => {
            validate(prior * scale)?;
            PhysicsShape::ScaledPrimitive { primitive, scale: prior * scale }
        }
        PhysicsShape::Hull { points } => PhysicsShape::Hull { points: points.into_iter().map(|p| p * scale).collect() },
        PhysicsShape::Trimesh { vertices, indices } => PhysicsShape::Trimesh { vertices: vertices.into_iter().map(|p| p * scale).collect(), indices },
        PhysicsShape::Plane { normal } => PhysicsShape::Plane { normal: (normal / scale).normalize_or_zero() },
    })
}

type Cache = std::collections::VecDeque<(Primitive, Vec3, SharedShape)>;
thread_local! { static CACHE: std::cell::RefCell<Cache> = const { std::cell::RefCell::new(std::collections::VecDeque::new()) }; }

pub(crate) fn build(primitive: Primitive, scale: Vec3) -> Option<SharedShape> {
    validate(scale).ok()?;
    // Quantize only the fallback's cache key/geometry, within 1 ppm. Round-off
    // from rotating the same TRS must not rebuild thousands of vertices each tick.
    let scale = scale.map(|v| f32::from_bits(v.to_bits().saturating_add(8) & !15));
    CACHE.with_borrow_mut(|cache| {
        if let Some((_, _, shape)) = cache.iter().find(|(p, s, _)| *p == primitive && *s == scale) { return Some(shape.clone()); }
        let (mut points, indices, axis) = match primitive {
            Primitive::Sphere { radius } => { let (p, i) = Ball::new(radius).to_trimesh(AZIMUTH, POLAR); (p, i, Axis::Y) }
            Primitive::Cylinder { radius, half_height, axis } => { let (p, i) = Cylinder::new(half_height, radius).to_trimesh(AZIMUTH); (p, i, axis) }
            Primitive::Cone { radius, half_height, axis } => { let (p, i) = Cone::new(half_height, radius).to_trimesh(AZIMUTH); (p, i, axis) }
            Primitive::Capsule { radius, half_height, axis } => {
                let (p, i) = Capsule::new_y((half_height - radius).max(0.0), radius).to_trimesh(AZIMUTH, POLAR);
                (p, i, axis)
            }
        };
        let rotation = axis.local_y_rotation();
        for point in &mut points { *point = (rotation * *point) * scale; }
        // Known convex topology: no QuickHull, direction-sampled reduction,
        // round_convex_hull or border radius can silently change the final shape.
        let shape = SharedShape::convex_mesh(points, &indices)?;
        if cache.len() == MAX_CACHED_SHAPES { cache.pop_front(); }
        cache.push_back((primitive, scale, shape.clone()));
        Some(shape)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rapier3d::parry::query::Ray;
    #[test]
    fn final_colliders_follow_each_axis_and_preserve_capsule_end_caps() {
        let scales = [Vec3::ONE, Vec3::new(3.0, 1.0, 1.0), Vec3::new(1.0, 3.0, 1.0),
            Vec3::new(1.0, 1.0, 3.0), Vec3::new(2.0, 3.0, 1.0), Vec3::new(2.0, 1.0, 3.0),
            Vec3::new(1.0, 2.0, 3.0), Vec3::new(2.0, 3.0, 4.0)];
        for axis in [Axis::X, Axis::Y, Axis::Z] {
            for original in [PhysicsShape::Sphere { radius: 1.0 }, PhysicsShape::Cylinder { radius: 1.0, half_height: 2.0, axis },
                PhysicsShape::Cone { radius: 1.0, half_height: 2.0, axis }, PhysicsShape::Capsule { radius: 1.0, half_height: 2.0, axis }] {
                let unscaled = original.to_shared_shape().unwrap();
                let rotation = original.collider_local_rotation();
                for scale in scales {
                    let scaled = scale_shape(original.clone(), scale).unwrap();
                    let final_shape = scaled.to_shared_shape().unwrap();
                    let scaled_rotation = scaled.collider_local_rotation();
                    // Compare support planes of the FINAL parry shape with the
                    // mathematically exact affine image, in many directions.
                    for i in 0..256 {
                        let t = i as f32 * 2.399_963_1;
                        let y = 1.0 - 2.0 * (i as f32 + 0.5) / 256.0;
                        let r = (1.0 - y * y).sqrt();
                        let direction = Vec3::new(r * t.cos(), y, r * t.sin());
                        let local = rotation.inverse() * (scale * direction);
                        let expected = scale * (rotation * unscaled.as_support_map().unwrap().local_support_point(local));
                        let actual = scaled_rotation * final_shape.as_support_map().unwrap().local_support_point(scaled_rotation.inverse() * direction);
                        let error = (expected.dot(direction) - actual.dot(direction)).abs();
                        assert!(error <= scale.max_element() * RELATIVE_SURFACE_TOLERANCE + 1e-5, "{original:?} {scale:?}: {error}");
                    }
                }
            }
        }
        let capsule = scale_shape(PhysicsShape::Capsule { radius: 1.0, half_height: 2.0, axis: Axis::Y }, Vec3::new(1.0, 3.0, 1.0)).unwrap();
        assert!(matches!(capsule, PhysicsShape::ScaledPrimitive { .. }));
        let sphere = scale_shape(PhysicsShape::Sphere { radius: 1.0 }, Vec3::new(2.0, 3.0, 4.0)).unwrap().to_shared_shape().unwrap();
        assert!((sphere.cast_local_ray(&Ray::new(Vec3::new(10.0, 0.0, 0.0), -Vec3::X), 20.0, true).unwrap() - 8.0).abs() < 1e-4);
        let expected_volume = 4.0 / 3.0 * std::f32::consts::PI * 24.0;
        assert!((sphere.mass_properties(1.0).mass() / expected_volume - 1.0).abs() < 0.01);
    }
    #[test]
    fn unsupported_scales_fail_explicitly() {
        let shape = PhysicsShape::Sphere { radius: 1.0 };
        for (scale, error) in [(Vec3::ZERO, ScaleError::Degenerate), (Vec3::new(-1.0, 1.0, 1.0), ScaleError::Reflection),
            (Vec3::splat(f32::NAN), ScaleError::NonFinite), (Vec3::new(1.0, 1.0, 1001.0), ScaleError::AspectRatio)] {
            assert_eq!(scale_shape(shape.clone(), scale).unwrap_err(), error);
        }
    }
}
