//! CPU positions matching the renderer's skinning dispatch, in stage/world space.

use bevy_ecs::prelude::*;
use glam::{Mat4, Vec3};
use idtx_usd::SkinningExecution;
use std::borrow::Cow;
use std::sync::OnceLock;

use crate::hydrator::mat4_from_usd_row_major;
use crate::{MeshComp, SkeletonPoseComp, SkinBindingComp, WorldTransform};

/// Derived, pose-local data. The hydrator invalidates this on mesh, binding,
/// palette and placement updates; despawning the mesh drops it with the entity.
/// Full native projections already carry deformed bounds, so points stay lazy
/// until an exact mesh query needs them. Pose-only bounds and all picking rays
/// in that pose share the same deformation without copying the vertex array.
#[derive(Component, Debug, Default)]
pub(crate) struct SkinnedMeshPoints(pub OnceLock<Vec<[f32; 3]>>);

pub(crate) fn mesh_world_points_cached(world: &World, entity: Entity) -> Cow<'_, [[f32; 3]]> {
    match world.get::<SkinnedMeshPoints>(entity) {
        Some(cache) => Cow::Borrowed(cache.0.get_or_init(|| deform_mesh(world, entity))),
        None => Cow::Owned(deform_mesh(world, entity)),
    }
}

/// Evaluate a mesh's current displayed points without applying a render basis.
/// GPU-linear points include skeleton world, joint deformation and geom-bind;
/// OpenUSD CPU points are already deformed in skeleton space. Rest-pose and
/// missing-palette fallbacks use the mesh transform, exactly as rendering does.
/// Authored hulls must subsequently be mapped into the collider prim's local
/// space; they remain static baked geometry, not vertices to skin again.
#[must_use]
pub fn mesh_world_points(world: &World, entity: Entity) -> Vec<[f32; 3]> {
    mesh_world_points_cached(world, entity).into_owned()
}

fn deform_mesh(world: &World, entity: Entity) -> Vec<[f32; 3]> {
    let Some(mesh) = world.get::<MeshComp>(entity) else {
        return Vec::new();
    };
    let mesh_world = world
        .get::<WorldTransform>(entity)
        .map_or(Mat4::IDENTITY, |w| w.matrix);
    let rigid = || {
        mesh.points.iter()
            .map(|p| mesh_world.transform_point3((*p).into()).to_array())
            .collect()
    };
    let Some(binding) = world.get::<SkinBindingComp>(entity) else {
        return rigid();
    };
    let skin = &binding.record;
    let pose = world.iter_entities().find_map(|e| {
        e.get::<SkeletonPoseComp>()
            .filter(|p| p.record.skeleton == skin.skeleton)
    });
    let Some(pose) = pose else {
        return rigid();
    };
    let skeleton_world = mat4_from_usd_row_major(&pose.record.skeleton_world_transform);
    match skin.execution {
        SkinningExecution::GpuClassicLinear if pose.record.skinning_transforms.len() <= 256 => {
            let bind = mat4_from_usd_row_major(&skin.geom_bind_transform);
            let palette: Vec<Mat4> = pose.record.skinning_transforms.iter()
                .map(|joint| skeleton_world * mat4_from_usd_row_major(joint) * bind)
                .collect();
            mesh.points.iter().enumerate().map(|(i, p)| {
                let point = Vec3::from(*p);
                let Some(influence) = skin.influences.get(i) else {
                    return palette.first()
                        .map_or(Vec3::ZERO, |m| m.transform_point3(point)).to_array();
                };
                let mut deformed = Vec3::ZERO;
                for (&joint, &weight) in influence.joints.iter().zip(&influence.weights) {
                    if weight != 0.0
                        && let Some(matrix) = palette.get(usize::from(joint)) {
                        deformed += matrix.transform_point3(point) * weight;
                    }
                }
                deformed.to_array()
            }).collect()
        }
        SkinningExecution::CpuOpenUsd => mesh.points.iter().enumerate()
            .map(|(i, _)| {
                let p = skin.cpu_skinned_points.get(i).copied().unwrap_or([0.0; 3]);
                skeleton_world.transform_point3(p.into()).to_array()
            }).collect(),
        _ => rigid(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BoundsComp, PopulatorRegistry, SceneHydrator};
    use idtx_usd::{StageService, ViewportProjection};

    fn scene() -> (StageService, SceneHydrator, Entity, ViewportProjection) {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/usd/skinning/skinning_two_joint.usda");
        let mut stage = StageService::open(path).unwrap();
        let mut scene = SceneHydrator::new(PopulatorRegistry::new());
        scene.apply_topology_delta(&stage.project_topology_paths(&[]).unwrap(), &stage);
        let full = stage.sample_viewport(0.25).unwrap();
        scene.apply_viewport_projection(&full).unwrap();
        let mesh = scene.entity_for_path("/World/Rig/Mesh").unwrap();
        (stage, scene, mesh, full)
    }

    fn assert_exact_bounds(scene: &SceneHydrator, mesh: Entity) {
        // This deliberately bypasses the cache: compare both native/reused and
        // pose-only bounds against independently evaluated displayed vertices.
        let points = deform_mesh(scene.world(), mesh);
        let inverse = scene.world().get::<WorldTransform>(mesh).unwrap().matrix.inverse();
        let mut minimum = Vec3::splat(f32::INFINITY);
        let mut maximum = Vec3::splat(f32::NEG_INFINITY);
        let mut local_minimum = minimum;
        let mut local_maximum = maximum;
        for point in points {
            let point = Vec3::from(point);
            minimum = minimum.min(point);
            maximum = maximum.max(point);
            local_minimum = local_minimum.min(inverse.transform_point3(point));
            local_maximum = local_maximum.max(inverse.transform_point3(point));
        }
        let bounds = scene.world().get::<BoundsComp>(mesh).unwrap();
        for (actual, expected) in [(bounds.minimum, minimum), (bounds.maximum, maximum),
            (bounds.local_minimum, local_minimum), (bounds.local_maximum, local_maximum)] {
            assert!(Vec3::from(actual).abs_diff_eq(expected, 1e-4), "{actual:?} != {expected:?}");
        }
    }

    #[test]
    #[ignore = "requires OpenUSD"]
    fn native_bounds_stay_lazy_and_pose_bounds_share_deformation_with_picking() {
        let (mut stage, mut scene, mesh, _) = scene();
        assert!(scene.world().get::<SkinnedMeshPoints>(mesh).unwrap().0.get().is_none(),
            "full projections must reuse native bounds without Rust vertex skinning");
        assert_exact_bounds(&scene, mesh);
        let skeleton = stage.prim_at_path("/World/Rig/Skeleton").unwrap();
        for tc in [0.5, 0.75, 1.0] {
            let poses = stage.sample_skeleton_poses(tc, &[skeleton]).unwrap();
            scene.apply_skeleton_poses(&poses).unwrap();
            assert_exact_bounds(&scene, mesh);
            let points = scene.world().get::<SkinnedMeshPoints>(mesh).unwrap().0.get().unwrap();
            let cached_address = points.as_ptr();
            let p: Vec<Vec3> = points[..3].iter().copied().map(Into::into).collect();
            let center = (p[0] + p[1] + p[2]) / 3.0;
            let normal = (p[1] - p[0]).cross(p[2] - p[0]).normalize();
            for _ in 0..3 {
                let hit = crate::picking::pick_prim(scene.world_mut(), center + normal * 0.25, -normal).unwrap();
                assert_eq!(hit.entity, mesh);
                assert_eq!(mesh_world_points_cached(scene.world(), mesh).as_ptr(), cached_address,
                    "bounds and repeated rays must borrow the same posed vertex array");
            }
            let full = stage.sample_viewport(tc).unwrap();
            let native = full.skin_bindings[0].skinned_bounds.unwrap();
            let bounds = scene.world().get::<BoundsComp>(mesh).unwrap();
            assert!(Vec3::from(bounds.minimum).abs_diff_eq(native.minimum.into(), 1e-4));
            assert!(Vec3::from(bounds.maximum).abs_diff_eq(native.maximum.into(), 1e-4));
        }
    }

    #[test]
    #[ignore = "requires OpenUSD"]
    fn deformation_cache_invalidates_for_geometry_bindings_placement_and_execution_changes() {
        let (_, mut scene, mesh, mut full) = scene();
        let initial = mesh_world_points(scene.world(), mesh);
        let geometry_version = scene.world().get::<MeshComp>(mesh).unwrap().geometry_version;
        // Simulate typed geometry/binding projections with no precomputed bounds.
        // Equal point counts must still invalidate the deformation cache.
        full.bounds.clear();
        full.meshes[0].points[0][0] += 2.0;
        scene.apply_viewport_projection(&full).unwrap();
        assert!(scene.world().get::<MeshComp>(mesh).unwrap().geometry_version > geometry_version);
        let changed = mesh_world_points(scene.world(), mesh);
        assert_ne!(changed, initial);
        assert_eq!(changed, deform_mesh(scene.world(), mesh));
        assert_exact_bounds(&scene, mesh);

        full.skin_bindings[0].geom_bind_transform[12] += 3.0;
        scene.apply_viewport_projection(&full).unwrap();
        let rebound = mesh_world_points(scene.world(), mesh);
        assert_ne!(rebound, changed);
        assert_eq!(rebound, deform_mesh(scene.world(), mesh));
        assert_exact_bounds(&scene, mesh);

        // Native CPU points are already skeleton-space; do not skin them again.
        full.skin_bindings[0].execution = SkinningExecution::CpuOpenUsd;
        full.skin_bindings[0].cpu_skinned_points = vec![[2.0, 3.0, 4.0]; 4];
        scene.apply_viewport_projection(&full).unwrap();
        let cpu = mesh_world_points(scene.world(), mesh);
        assert_eq!(cpu, deform_mesh(scene.world(), mesh));
        assert_ne!(cpu, rebound);
        assert_exact_bounds(&scene, mesh);

        full.skin_bindings[0].execution = SkinningExecution::RestPose;
        scene.apply_viewport_projection(&full).unwrap();
        let rest = mesh_world_points(scene.world(), mesh);
        assert_ne!(rest, cpu);
        let prim = full.skin_bindings[0].prim;
        scene.apply_transform_samples(&[idtx_usd::TransformRecord {
            prim, world_matrix: Mat4::from_translation(Vec3::new(20.0, 5.0, 0.0)).to_cols_array(),
        }]).unwrap();
        assert!(scene.world().get::<SkinnedMeshPoints>(mesh).unwrap().0.get().is_none());
        let moved = mesh_world_points(scene.world(), mesh);
        assert_ne!(moved, rest);
        assert_eq!(moved, deform_mesh(scene.world(), mesh));
    }

    #[test]
    #[ignore = "requires OpenUSD"]
    fn deformation_cache_invalidates_when_a_bound_skeleton_is_removed() {
        for topology_delta in [false, true] {
            let (stage, mut scene, mesh, _) = scene();
            let posed = mesh_world_points(scene.world(), mesh);
            if topology_delta {
                let skeleton = stage.prim_at_path("/World/Rig/Skeleton").unwrap();
                scene.apply_topology_delta(&idtx_usd::TopologyDelta {
                    upserts: Vec::new(), removed: [skeleton].into_iter().collect(),
                }, &stage);
            } else {
                assert_eq!(scene.despawn_subtree("/World/Rig/Skeleton"), 1);
            }
            assert!(scene.world().get::<SkinnedMeshPoints>(mesh).unwrap().0.get().is_none());
            let fallback = mesh_world_points(scene.world(), mesh);
            assert_ne!(fallback, posed);
            assert_eq!(fallback, deform_mesh(scene.world(), mesh));
        }
    }
}
