//! Headless round-trip test for collision convex-hull generation:
//! [`StudioSession::gather_collision_mesh_points`] →
//! [`idtx_hull_gen::generate_convex_hull`] → [`StudioSession::author_collision_hull`].
//!
//! Validates the whole new surface end to end: the gprim-pruning mesh gather,
//! the quickhull compute, and — crucially — the new `point3f[]` / `int[]` FFI
//! authoring path (`set-property-point3-array` / `set-property-int-array` in the
//! C++ shim) by reading the authored arrays back through `inspect_prim`.
//!
//! `#[ignore]` because it links the `OpenUSD` monolith (needs `IDTX_USD_DIR` + the
//! runtime libs on the loader path) and spins up a headless wgpu device:
//!
//! ```bash
//! IDTX_USD_DIR=… \
//!   cargo test -p idtx-studio-session --features authoring -- --ignored collision_hull
//! ```

#![cfg(feature = "authoring")]

use std::path::PathBuf;

use idtx_hull_gen::HullParams;
use idtx_studio_session::{RenderWorldUnitScale, StudioSession, TextureDecodeConfig};

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/usd")
        .join(name)
}

fn headless_device() -> (wgpu::Device, wgpu::Queue) {
    pollster::block_on(async {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                compatible_surface: None,
                force_fallback_adapter: false,
            })
            .await
            .expect("a headless wgpu adapter");
        adapter
            .request_device(&wgpu::DeviceDescriptor {
                label: Some("idtx-collision-hull-test"),
                required_features: wgpu::Features::empty(),
                required_limits: wgpu::Limits::default(),
                memory_hints: wgpu::MemoryHints::default(),
                trace: wgpu::Trace::Off,
                experimental_features: wgpu::ExperimentalFeatures::default(),
            })
            .await
            .expect("a headless wgpu device")
    })
}

fn authored_summary(session: &mut StudioSession, prim: &str, attr: &str) -> String {
    session
        .inspect_prim(prim)
        .expect("inspect")
        .into_iter()
        .find(|p| p.name == attr && p.authored)
        .map(|p| p.value_summary)
        .unwrap_or_default()
}

#[test]
#[ignore = "requires OpenUSD link + headless GPU"]
fn generate_hull_gathers_subtree_and_authors_arrays() {
    idtx_usd_extension::install().expect("register IDTX USD schema plugin");

    // OpenUSD shares SdfLayer objects by identifier; isolate mutable fixtures
    // from the removal test when this test binary runs in parallel.
    let dir = tempfile::tempdir().unwrap();
    let stage = dir.path().join("hull.usda");
    std::fs::copy(fixture("schema/idtx_collision_hull.usda"), &stage).unwrap();
    let (device, queue) = headless_device();
    let mut session = StudioSession::open_with_gpu(
        stage,
        device,
        queue,
        [64, 64],
        TextureDecodeConfig::FULL_RESOLUTION,
        RenderWorldUnitScale::METRE,
    )
    .expect("open hull fixture");

    // Gather on the Xform descends into both child cubes (8 + 8 points),
    // transformed into the Xform's local space.
    let group_points = session.gather_collision_mesh_points("/World/Group");
    assert_eq!(group_points.len(), 16, "both child cubes should be gathered");
    // BoxB is offset +3 in X, so the combined cloud spans X ∈ [-1, 4].
    let max_x = group_points.iter().map(|p| p[0]).fold(f32::MIN, f32::max);
    assert!((max_x - 4.0).abs() < 1e-4, "BoxB offset must land in group space, got max_x={max_x}");

    // Gathering on a Mesh gprim uses only its own 8 points — no child visit (and
    // a Mesh never has mesh children per the gprim-nesting rule).
    let box_points = session.gather_collision_mesh_points("/World/Group/BoxA");
    assert_eq!(box_points.len(), 8, "a Mesh gprim contributes only its own points");

    // Compute + author the hull of the two-cube cloud.
    let hull = idtx_hull_gen::generate_convex_hull(&group_points, &HullParams::default())
        .expect("hull of two cubes");
    assert!(hull.points.len() >= 8, "a two-box union hull has at least 8 corners");
    assert_eq!(hull.triangles.len() % 3, 0, "triangle indices come in triples");

    session
        .apply_collision_api("/World/Group")
        .expect("apply collision schema");
    session
        .author_collision_hull("/World/Group", &hull.points, &hull.triangles)
        .expect("author hull arrays");

    // Read the authored arrays back through the FFI — proves the new
    // point3f[]/int[] authoring + eval round-trips.
    let points_summary = authored_summary(&mut session, "/World/Group", "idtx:collision:hull:points");
    let tris_summary = authored_summary(&mut session, "/World/Group", "idtx:collision:hull:triangles");
    assert!(!points_summary.is_empty(), "hull:points must be authored");
    assert!(!tris_summary.is_empty(), "hull:triangles must be authored");

    // Authoring the hull also stamps the OpenUSD-standard convex-hull mesh
    // collider so a standard DCC reads it: physics:approximation = convexHull on
    // an applied UsdPhysicsMeshCollisionAPI.
    let approx = authored_summary(&mut session, "/World/Group", "physics:approximation");
    assert!(
        approx.contains("convexHull"),
        "physics:approximation must be convexHull; got {approx:?}"
    );
    let api = session
        .inspect_prim("/World/Group")
        .expect("inspect")
        .into_iter()
        .find(|p| p.name == "apiSchemas")
        .map(|p| p.value_summary)
        .unwrap_or_default();
    assert!(
        api.contains("PhysicsMeshCollisionAPI"),
        "the mesh-collision schema must be applied; got {api:?}"
    );
}

/// Round-trip the collision inspector's **Remove Collision**: a convex-hull mesh
/// collider is authored (schemas + the bulky `point3f[]`/`int[]` hull arrays),
/// then [`StudioSession::remove_collision_api`] must strip every applied collider
/// schema AND clear the owned authored opinions — the stale hull arrays included,
/// which is the whole point (dead `idtx:collision:hull:*` data otherwise bloats
/// the layer).
#[test]
#[ignore = "requires OpenUSD link + headless GPU"]
fn remove_collision_api_strips_schemas_and_hull() {
    idtx_usd_extension::install().expect("register IDTX USD schema plugin");

    let dir = tempfile::tempdir().unwrap();
    let stage = dir.path().join("hull.usda");
    std::fs::copy(fixture("schema/idtx_collision_hull.usda"), &stage).unwrap();
    let (device, queue) = headless_device();
    let mut session = StudioSession::open_with_gpu(
        stage,
        device,
        queue,
        [64, 64],
        TextureDecodeConfig::FULL_RESOLUTION,
        RenderWorldUnitScale::METRE,
    )
    .expect("open hull fixture");

    // Author a full convex-hull mesh collider on the group (schemas + hull arrays).
    let points = session.gather_collision_mesh_points("/World/Group");
    let hull = idtx_hull_gen::generate_convex_hull(&points, &HullParams::default())
        .expect("hull of two cubes");
    session
        .apply_collision_api("/World/Group")
        .expect("apply collision schema");
    session
        .author_collision_hull("/World/Group", &hull.points, &hull.triangles)
        .expect("author hull arrays");

    // Precondition: the hull arrays are authored before removal.
    assert!(
        !authored_summary(&mut session, "/World/Group", "idtx:collision:hull:points").is_empty(),
        "hull:points must be authored before removal"
    );

    // Remove: reports exactly the applied collider schema set (mesh → all three),
    // ordered standard-first then the reduced addendum.
    let removed = session
        .remove_collision_api("/World/Group")
        .expect("remove collision");
    assert_eq!(
        removed,
        vec![
            "PhysicsCollisionAPI".to_owned(),
            "PhysicsMeshCollisionAPI".to_owned(),
            "IdtxCollisionAPI".to_owned(),
        ],
        "removal reports every applied collider schema"
    );

    // The schemas are gone from the composed apiSchemas.
    let api = session
        .inspect_prim("/World/Group")
        .expect("inspect")
        .into_iter()
        .find(|p| p.name == "apiSchemas")
        .map(|p| p.value_summary)
        .unwrap_or_default();
    for schema in ["PhysicsCollisionAPI", "PhysicsMeshCollisionAPI", "IdtxCollisionAPI"] {
        assert!(
            !api.contains(schema),
            "{schema} must be removed from apiSchemas; got {api:?}"
        );
    }

    // Every owned authored opinion is cleared — the stale hull arrays especially.
    for attr in [
        "physics:collisionEnabled",
        "physics:approximation",
        "idtx:collision:channel",
        "idtx:collision:hull:points",
        "idtx:collision:hull:triangles",
    ] {
        let summary = authored_summary(&mut session, "/World/Group", attr);
        assert!(
            summary.is_empty(),
            "{attr} must be cleared on Remove Collision; got {summary:?}"
        );
    }
}

#[test]
#[ignore = "requires OpenUSD link + headless GPU"]
fn collision_gather_includes_skinning_and_maps_back_to_collider_space() {
    let (device, queue) = headless_device();
    let mut session = StudioSession::open_with_gpu(
        fixture("skinning/skinning_two_joint.usda"), device, queue, [64, 64],
        TextureDecodeConfig::FULL_RESOLUTION, RenderWorldUnitScale::METRE,
    ).expect("open skinned fixture");
    let mesh_points = session.gather_collision_mesh_points("/World/Rig/Mesh");
    let rig_points = session.gather_collision_mesh_points("/World/Rig");
    assert_eq!(mesh_points.len(), 4);
    assert_eq!(rig_points, mesh_points);
    // Both mesh and rig world transforms translate (10,5,0). The skeleton
    // geom-bind adds (1,2,0), which must survive mapping back into rig space.
    assert!((mesh_points[0][0] - 0.5).abs() < 1e-4);
    assert!((mesh_points[0][1] - 2.0).abs() < 1e-4);
    assert!((mesh_points[0][2] + 0.5).abs() < 1e-4);
    session.apply_playback_request(idtx_scene::PlaybackRequest::Scrub(0.5));
    session.tick_animation(0.0).unwrap();
    let moved = session.gather_collision_mesh_points("/World/Rig/Mesh");
    assert_ne!(moved, mesh_points, "hull gather follows the current joint pose");
    let mesh = session.world().iter_entities().find(|e| e.get::<idtx_scene::PrimNode>()
        .is_some_and(|n| n.path == "/World/Rig/Mesh")).unwrap().id();
    let points = idtx_scene::mesh_world_points(session.world(), mesh);
    let p: Vec<glam::Vec3> = points[..3].iter().copied().map(Into::into).collect();
    let center = (p[0] + p[1] + p[2]) / 3.0;
    let normal = (p[1] - p[0]).cross(p[2] - p[0]).normalize();
    let hit = idtx_scene::picking::pick_prim(session.world_mut(),
        center + normal * 0.25, -normal).expect("deformed bounds and palette-only BVH refit");
    assert_eq!(session.world().get::<idtx_scene::PrimNode>(hit.entity).unwrap().path, "/World/Rig/Mesh");
}

/// Optional real-asset regression. Uses only temporary host-layer opinions;
/// never modifies the supplied USDZ. Point IDTX_COLLISION_ASSET at a biplane
/// with authored colliders/body (e.g. the reported toy_biplane.usdz).
#[test]
#[ignore = "requires OpenUSD link + headless GPU + IDTX_COLLISION_ASSET"]
fn skinned_biplane_payload_hulls_resolve_and_highlight_the_body() {
    use glam::{Mat4, Vec3, Vec4};
    use idtx_scene::{BoundsComp, CollisionBodyComp, CollisionComp, MeshComp, PrimNode, SkinBindingComp, WorldTransform};
    use idtx_scene::picking::{RayFilter, pick_prim_filtered};

    let asset = std::env::var("IDTX_COLLISION_ASSET").expect("set IDTX_COLLISION_ASSET");
    idtx_usd_extension::install().expect("register schemas");
    let dir = tempfile::tempdir().unwrap();
    let host = dir.path().join("payload.usda");
    std::fs::write(&host, format!(r#"#usda 1.0
(
    defaultPrim = "World"
    upAxis = "Y"
    metersPerUnit = 1
)
def Xform "World" {{
    def SkelRoot "Plane" (prepend payload = @{asset}@) {{
        double3 xformOp:translate = (3, 2, -4)
        double3 xformOp:rotateXYZ = (0, 30, 0)
        double3 xformOp:scale = (0.1, 0.1, 0.1)
        uniform token[] xformOpOrder = ["xformOp:translate", "xformOp:rotateXYZ", "xformOp:scale"]
    }}
}}
"#)).unwrap();
    let (device, queue) = headless_device();
    let mut session = StudioSession::open_with_gpu(
        &host, device, queue, [64, 64], TextureDecodeConfig::FULL_RESOLUTION,
        RenderWorldUnitScale::METRE,
    ).expect("open payload host");
    let paths: Vec<String> = session.world().iter_entities().filter_map(|e| {
        (e.contains::<MeshComp>() && e.contains::<CollisionComp>())
            .then(|| e.get::<PrimNode>().unwrap().path.clone())
    }).collect();
    assert!(!paths.is_empty(), "asset must have authored colliders");
    // Existing offset hulls must also be queryable before regeneration. Their
    // narrow-phase geometry is intentional authored data, not render geometry.
    let entity = session.world().iter_entities().find(|e| e.contains::<CollisionComp>()).unwrap().id();
    let col = session.world().get::<CollisionComp>(entity).unwrap();
    let xf = session.world().get::<WorldTransform>(entity).unwrap().matrix;
    let p: Vec<Vec3> = col.hull_triangles[..3].iter()
        .map(|&i| xf.transform_point3(col.hull_points[i as usize].into())).collect();
    let center = (p[0] + p[1] + p[2]) / 3.0;
    let normal = (p[1] - p[0]).cross(p[2] - p[0]).normalize();
    let filter = RayFilter { require_collidable: true, ..RayFilter::default() };
    let hit = pick_prim_filtered(session.world_mut(), center + normal * 2.0, -normal, &filter)
        .expect("existing offset payload hull must reach the narrow phase");
    assert!(idtx_scene::collision_body_of(session.world(), hit.entity).is_some());
    for path in &paths {
        let points = session.gather_collision_mesh_points(path);
        let hull = idtx_hull_gen::generate_convex_hull(&points, &HullParams::default()).expect("skinned hull");
        session.author_collision_hull(path, &hull.points, &hull.triangles).unwrap();
    }
    session.tick().expect("hydrate authored hulls");
    // The real asset's body is inside the payload. USD remaps every descendant
    // identity/parent; a leaf hit must still climb to this rig, not the host.
    let body = session.world().iter_entities().find(|e| e.contains::<CollisionBodyComp>())
        .expect("asset must have an authored collision body").id();
    let body_path = session.world().get::<PrimNode>(body).unwrap().path.clone();
    assert!(body_path.starts_with("/World/Plane/"));
    let filter = RayFilter { require_collidable: true, ..RayFilter::default() };
    for path in &paths {
        let entity = session.world().iter_entities().find(|e| e.get::<PrimNode>().is_some_and(|n| &n.path == path)).unwrap().id();
        let world = session.world();
        let col = world.get::<CollisionComp>(entity).unwrap();
        let xf = world.get::<WorldTransform>(entity).map_or(Mat4::IDENTITY, |w| w.matrix);
        let bounds = world.get::<BoundsComp>(entity).unwrap();
        let official = world.get::<SkinBindingComp>(entity).unwrap().record.skinned_bounds
            .expect("native skinned bounds");
        assert!((Vec3::from(bounds.minimum) - Vec3::from(official.minimum)).length() < 0.002);
        assert!((Vec3::from(bounds.maximum) - Vec3::from(official.maximum)).length() < 0.002);
        for p in &col.hull_points {
            let p = xf.transform_point3((*p).into());
            assert!(p.cmpge(Vec3::from(bounds.minimum) - Vec3::splat(0.002)).all()
                && p.cmple(Vec3::from(bounds.maximum) + Vec3::splat(0.002)).all(),
                "baked hull must cover the displayed pose, not rest geometry: {path}");
        }
        let tri = &col.hull_triangles[..3];
        let p: Vec<Vec3> = tri.iter().map(|&i| xf.transform_point3(col.hull_points[i as usize].into())).collect();
        let center = (p[0] + p[1] + p[2]) / 3.0;
        let normal = (p[1] - p[0]).cross(p[2] - p[0]).normalize();
        let hit = pick_prim_filtered(session.world_mut(), center + normal * 2.0, -normal, &filter).expect("payload hull ray hit");
        assert_eq!(idtx_scene::collision_body_of(session.world(), hit.entity), Some(body));
    }
    let leaf_count = session.world().iter_entities().filter(|e| {
        e.contains::<MeshComp>() && e.get::<PrimNode>().is_some_and(|n| n.path.starts_with(&format!("{body_path}/")))
    }).count();
    let highlights = session.resolve_overlay_highlights_external(&[idtx_behavior::OverlayCommand {
        target: idtx_behavior_abi::Entity::from_bits(body.to_bits()),
        op: idtx_behavior::OverlayOp::HighlightOutline { color: Vec4::ONE, thickness_px: 6.0 },
    }], &[]);
    assert_eq!(highlights, leaf_count, "body highlight must expand to every mesh, not just the hit leaf");
    assert!(highlights > 1);
}

/// Check the actual pixel output, not just leaf expansion. Uses the supplied
/// asset's existing hulls unchanged and an Xform payload holder, as in Cabbage.
#[cfg(feature = "metrics")]
#[test]
#[ignore = "requires OpenUSD link + headless GPU + IDTX_COLLISION_ASSET"]
fn skinned_payload_body_outline_renders_without_rebaking_colliders() {
    use glam::{Vec3, Vec4};
    use idtx_scene::{CollisionBodyComp, CollisionComp, MeshComp, PrimNode, WorldTransform};
    use idtx_scene::picking::{RayFilter, pick_prim_filtered};

    let asset = std::env::var("IDTX_COLLISION_ASSET").expect("set IDTX_COLLISION_ASSET");
    idtx_usd_extension::install().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let host = dir.path().join("outline.usda");
    std::fs::write(&host, format!(r#"#usda 1.0
(
    defaultPrim = "World"
    upAxis = "Y"
    metersPerUnit = 1
)
def Xform "World" {{
    def Xform "Figure" (prepend payload = @{asset}@) {{
        double3 xformOp:translate = (0.72, 1.05, -1.41)
        double3 xformOp:scale = (0.01, 0.01, 0.01)
        uniform token[] xformOpOrder = ["xformOp:translate", "xformOp:scale"]
    }}
}}
"#)).unwrap();
    let (device, queue) = headless_device();
    let mut session = StudioSession::open_with_gpu(&host, device, queue, [256, 256],
        TextureDecodeConfig::FULL_RESOLUTION, RenderWorldUnitScale::METRE).unwrap();
    let body = session.world().iter_entities().find(|e| e.contains::<CollisionBodyComp>())
        .expect("authored body").id();
    let body_path = session.world().get::<PrimNode>(body).unwrap().path.clone();
    let colliders: Vec<_> = session.world().iter_entities().filter(|e| e.contains::<CollisionComp>()).map(|e| e.id()).collect();
    assert!(!colliders.is_empty());
    let filter = RayFilter { require_collidable: true, channel_mask: idtx_behavior_abi::CHANNEL_INTERACTION,
        ..RayFilter::default() };
    for &entity in &colliders {
        let col = session.world().get::<CollisionComp>(entity).unwrap();
        assert!(col.enabled);
        let xf = session.world().get::<WorldTransform>(entity).unwrap().matrix;
        // Choose a non-degenerate hull face (the first may be nearly coplanar).
        let (center, normal) = col.hull_triangles.chunks_exact(3).find_map(|t| {
            let p: Vec<Vec3> = t.iter().map(|&i| xf.transform_point3(col.hull_points[i as usize].into())).collect();
            let normal = (p[1] - p[0]).cross(p[2] - p[0]);
            (normal.length_squared() > 1e-12).then(|| ((p[0] + p[1] + p[2]) / 3.0, normal.normalize()))
        }).expect("usable hull face");
        let hit = pick_prim_filtered(session.world_mut(), center + normal * 0.25, -normal, &filter)
            .expect("interaction channel reaches the existing hull");
        assert_eq!(idtx_scene::collision_body_of(session.world(), hit.entity), Some(body));
    }
    session.render_one_frame(false);
    session.render_one_frame(false);
    let baseline = session.read_pixels().unwrap();
    let leaves = session.world().iter_entities().filter(|e| e.contains::<MeshComp>()
        && e.get::<PrimNode>().is_some_and(|n| n.path.starts_with(&format!("{body_path}/")))).count();
    let resolved = session.resolve_overlay_highlights_external(&[idtx_behavior::OverlayCommand {
        target: idtx_behavior_abi::Entity::from_bits(body.to_bits()),
        op: idtx_behavior::OverlayOp::HighlightOutline { color: Vec4::new(1.0, 0.0, 1.0, 1.0), thickness_px: 6.0 },
    }], &[]);
    assert_eq!(resolved, leaves, "outline expands over all meshes in the body");
    assert!(resolved > 1);
    session.render_one_frame(false);
    let outlined = session.read_pixels().unwrap();
    let changed = baseline.chunks_exact(4).zip(outlined.chunks_exact(4)).filter(|(a, b)| a != b).count();
    let outline_pixels = baseline.chunks_exact(4).zip(outlined.chunks_exact(4))
        .filter(|(a, b)| a != b && b[0] > 200 && b[1] < 30 && b[2] > 200).count();
    eprintln!("{asset}: {} interaction colliders, {resolved} body meshes, {changed} changed outline pixels", colliders.len());
    assert!(outline_pixels > 100, "whole-body outline must actually render the requested magenta pixels");
    if let Ok(output) = std::env::var("IDTX_HIGHLIGHT_OUTPUT") {
        image::save_buffer(output, &outlined, 256, 256, image::ColorType::Rgba8).unwrap();
    }
}
