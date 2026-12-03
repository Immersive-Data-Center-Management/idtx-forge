//! A UI visibility change re-extracts the entire snapshot. Axial primitives must
//! look identical before and after it, including after transform-only updates.
use super::RenderWorldSnapshot;
use crate::mesh::GpuMeshDesc;
use bevy_ecs::prelude::*;
use glam::{Mat3, Mat4, Quat, Vec3};
use idtx_scene::{ExtendedGprimComp, NativeInstanceComp, PointInstancerComp, PrimNode, WorldTransform};
use idtx_usd::{ExtendedGprimKind, GprimAxis, PrimId, PrimState, StageGeneration};

const KINDS: [ExtendedGprimKind; 3] = [
    ExtendedGprimKind::Cone, ExtendedGprimKind::Cylinder, ExtendedGprimKind::Capsule,
];

fn node(slot: u32, path: &str) -> PrimNode {
    PrimNode {
        prim: PrimId::from_raw_parts(slot, StageGeneration::from_raw(1)),
        path: path.into(), parent: None, name: path.rsplit('/').next().unwrap().into(),
        type_name: "Xform".into(),
        state: PrimState { active: true, defined: true, loaded: true },
        is_pseudo_root: false, local_layer_identifier: None,
    }
}

fn shape(kind: ExtendedGprimKind, axis: GprimAxis, prototype_only: bool) -> ExtendedGprimComp {
    ExtendedGprimComp {
        kind, axis, radius: 0.3, height: 1.4, prototype_only,
        display_colors: vec![], material_path: None, double_sided: false,
    }
}

fn pose(offset: f32) -> Mat4 {
    // Includes rotated, non-uniformly scaled parents and child placement.
    Mat4::from_scale_rotation_translation(
        Vec3::new(0.8, 1.3, 0.6), Quat::from_rotation_y(0.4), Vec3::new(2.0, 0.3, -1.0),
    ) * Mat4::from_scale_rotation_translation(
        Vec3::new(0.7, 0.9, 1.2), Quat::from_rotation_z(offset), Vec3::new(offset, 1.0, -2.0),
    )
}

fn assert_draw_matches(a: &GpuMeshDesc, a_world: Mat4, b: &GpuMeshDesc, b_world: Mat4) {
    assert_eq!(a.indices, b.indices);
    assert_eq!(a.positions.len(), b.positions.len());
    for (a, b) in a.positions.iter().zip(&b.positions) {
        assert!(a_world.transform_point3(Vec3::from(*a)).abs_diff_eq(
            b_world.transform_point3(Vec3::from(*b)), 0.00001),
            "a full redraw changed a primitive's rendered position/orientation/scale");
    }
    let a_normal = Mat3::from_mat4(a_world).inverse().transpose();
    let b_normal = Mat3::from_mat4(b_world).inverse().transpose();
    for (a, b) in a.normals.iter().zip(&b.normals) {
        assert!((a_normal * Vec3::from(*a)).normalize().abs_diff_eq(
            (b_normal * Vec3::from(*b)).normalize(), 0.00001));
    }
}

fn check_transform_patch(native: bool) {
    let basis = Mat4::from_rotation_x(0.23) * Mat4::from_scale(Vec3::splat(0.01));
    for kind in KINDS {
        for axis in GprimAxis::ALL {
            let mut world = World::new();
            let root = node(1, if native { "/__Prototype_1" } else { "/World/Shape" });
            let prim = root.prim;
            let entity = world.spawn((root, shape(kind, axis, native),
                WorldTransform { matrix: if native { Mat4::IDENTITY } else { pose(0.1) } })).id();
            let target = if native {
                world.spawn((node(2, "/World/Shape"), NativeInstanceComp { prototype: prim, purposes: vec![] },
                    WorldTransform { matrix: pose(0.1) })).id()
            } else { entity };
            let mut warm = RenderWorldSnapshot::extract(&mut world, 1.0, basis);
            let serial = warm.serial;
            for offset in [0.4, -0.7, 0.9] {
                let matrix = pose(offset);
                world.entity_mut(target).insert(WorldTransform { matrix });
                warm.patch_world_matrices(&[("/World/Shape".into(), matrix.to_cols_array())], basis);
                let fresh = RenderWorldSnapshot::extract(&mut world, 1.0, basis);
                if native {
                    let a = &warm.instanced_batches[0]; let b = &fresh.instanced_batches[0];
                    assert_draw_matches(&a.mesh, a.instance_transforms[0], &b.mesh, b.instance_transforms[0]);
                } else {
                    let a = &warm.meshes[0]; let b = &fresh.meshes[0];
                    assert_draw_matches(&a.mesh, a.world_matrix, &b.mesh, b.world_matrix);
                }
                assert_eq!(warm.serial, serial, "movement must retain the geometry cache");
                assert_eq!(world.get::<WorldTransform>(target).unwrap().matrix, matrix);
            }
        }
    }
}

#[test]
fn axial_transform_patch_matches_full_redraw() { check_transform_patch(false); }

#[test]
fn native_axial_transform_patch_matches_full_redraw() { check_transform_patch(true); }

#[test]
fn axial_geometry_edits_and_spawn_splices_match_full_redraw() {
    for kind in KINDS {
        let mut world = World::new();
        let root = node(1, "/World/Shape");
        let prim = root.prim;
        let entity = world.spawn((root, shape(kind, GprimAxis::Y, false),
            WorldTransform { matrix: pose(0.1) })).id();
        let mut warm = RenderWorldSnapshot::default();
        assert!(warm.splice_subtree(&mut world, Mat4::IDENTITY, &[prim], &[]));
        let mut previous_serial = warm.meshes[0].mesh.serial;
        let mut previous_positions = warm.meshes[0].mesh.positions.clone();
        for axis in [GprimAxis::X, GprimAxis::Z, GprimAxis::Y] {
            world.get_mut::<ExtendedGprimComp>(entity).unwrap().axis = axis;
            warm.patch_mesh_geometry(&mut world, Mat4::IDENTITY, &["/World/Shape".into()]);
            let fresh = RenderWorldSnapshot::extract(&mut world, 1.0, Mat4::IDENTITY);
            let a = &warm.meshes[0]; let b = &fresh.meshes[0];
            assert_draw_matches(&a.mesh, a.world_matrix, &b.mesh, b.world_matrix);
            assert_eq!(a.mesh.serial, b.mesh.serial, "unchanged geometry must reuse its cache");
            if a.mesh.positions != previous_positions {
                assert_ne!(a.mesh.serial, previous_serial, "changed vertices must invalidate vertex buffers");
            }
            previous_serial = a.mesh.serial;
            previous_positions.clone_from(&a.mesh.positions);
            assert_eq!(a.mesh.local_aabb, crate::mesh::aabb_of_positions(&a.mesh.positions));
            let mut spawned = RenderWorldSnapshot::default();
            assert!(spawned.splice_subtree(&mut world, Mat4::IDENTITY, &[prim], &[]));
            assert_draw_matches(&spawned.meshes[0].mesh, spawned.meshes[0].world_matrix,
                &b.mesh, b.world_matrix);

            let matrix = pose(0.6);
            world.entity_mut(entity).insert(WorldTransform { matrix });
            warm.patch_world_matrices(&[("/World/Shape".into(), matrix.to_cols_array())], Mat4::IDENTITY);
            let fresh = RenderWorldSnapshot::extract(&mut world, 1.0, Mat4::IDENTITY);
            assert_draw_matches(&warm.meshes[0].mesh, warm.meshes[0].world_matrix,
                &fresh.meshes[0].mesh, fresh.meshes[0].world_matrix);
        }
    }
}

#[test]
fn axial_geometry_matches_usd_axis_bounds() {
    for kind in KINDS {
        for (dimension, axis) in GprimAxis::ALL.into_iter().enumerate() {
            let mut world = World::new();
            world.spawn((node(1, "/Shape"), shape(kind, axis, false),
                WorldTransform { matrix: Mat4::IDENTITY }));
            let snapshot = RenderWorldSnapshot::extract(&mut world, 1.0, Mat4::IDENTITY);
            let draw = &snapshot.meshes[0];
            let mut minimum = Vec3::splat(f32::INFINITY);
            let mut maximum = Vec3::splat(f32::NEG_INFINITY);
            for p in &draw.mesh.positions {
                let p = draw.world_matrix.transform_point3(Vec3::from(*p));
                minimum = minimum.min(p); maximum = maximum.max(p);
            }
            let mut half = Vec3::splat(0.3);
            half[dimension] = if kind == ExtendedGprimKind::Capsule { 1.0 } else { 0.7 };
            assert!(minimum.abs_diff_eq(-half, 0.00001) && maximum.abs_diff_eq(half, 0.00001),
                "{kind:?}/{axis:?} geometry must use the USD axis exactly once");
        }
    }
}

#[test]
fn axial_point_instances_match_direct_geometry_after_placement_updates() {
    for kind in KINDS {
        for axis in GprimAxis::ALL {
            let mut world = World::new();
            let root = node(1, "/Prototype");
            let prim = root.prim;
            world.spawn((root, shape(kind, axis, true), WorldTransform { matrix: Mat4::IDENTITY }));
            let owner = world.spawn((node(2, "/Instances"), WorldTransform { matrix: Mat4::IDENTITY },
                PointInstancerComp { prototypes: vec![prim], proto_indices: vec![0],
                    transforms: vec![pose(0.1).to_cols_array()], ids: vec![7], mask: vec![],
                    opacities: vec![], runtime_dynamic: true })).id();
            let direct = world.spawn((node(3, "/Direct"), shape(kind, axis, false),
                WorldTransform { matrix: pose(0.1) })).id();
            let mut warm = RenderWorldSnapshot::extract(&mut world, 1.0, Mat4::IDENTITY);
            for offset in [0.1, 0.7] {
                world.get_mut::<PointInstancerComp>(owner).unwrap().transforms[0] = pose(offset).to_cols_array();
                world.entity_mut(direct).insert(WorldTransform { matrix: pose(offset) });
                assert!(warm.patch_point_instancers(&world, &[("/Instances".into(), false)], Mat4::IDENTITY));
                let fresh = RenderWorldSnapshot::extract(&mut world, 1.0, Mat4::IDENTITY);
                let a = &warm.instanced_batches[0]; let b = &fresh.meshes[0];
                assert_draw_matches(&a.mesh, a.instance_transforms[0], &b.mesh, b.world_matrix);
            }
        }
    }
}
