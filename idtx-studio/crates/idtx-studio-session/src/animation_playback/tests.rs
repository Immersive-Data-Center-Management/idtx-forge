//! Differential native sampling and warm-render ownership regressions (R17/R18).
use super::*;

fn gpu() -> (wgpu::Device, wgpu::Queue) {
    pollster::block_on(async {
        wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle())
            .request_adapter(&wgpu::RequestAdapterOptions::default()).await.unwrap()
            .request_device(&wgpu::DeviceDescriptor::default()).await.unwrap()
    })
}

fn rendered_matrix(session: &StudioSession, path: &str) -> Mat4 {
    let snapshot = session.last_snapshot.as_ref().unwrap();
    if let Some(mesh) = snapshot.meshes.iter().find(|mesh| mesh.prim_path == path) {
        return mesh.world_matrix;
    }
    for batch in &snapshot.instanced_batches {
        if let Some(index) = batch.instance_prim_paths.iter().position(|p| p == path) {
            return batch.instance_transforms[index];
        }
    }
    panic!("missing rendered prim {path}");
}

#[test]
#[ignore = "requires OpenUSD and headless GPU"]
fn interruption_restores_disjoint_targets_and_preserves_new_overlap_on_a_paused_timeline() {
    idtx_usd_extension::install().unwrap();
    for overlapping in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("interrupt.usda");
        let extra = if overlapping { ", </World/Shared>" } else { "" };
        let mut text = format!(r#"#usda 1.0
(
    defaultPrim = "World"
    timeCodesPerSecond = 24
    startTimeCode = 0
    endTimeCode = 24
    metersPerUnit = 1
    upAxis = "Y"
)
def Xform "World" {{
    custom uniform int idtx:animation:contractVersion = 1
    custom uniform token[] idtx:animation:clipNames = ["first", "second"]
    custom uniform timecode idtx:animation:first:start = 0
    custom uniform timecode idtx:animation:first:end = 24
    custom rel idtx:animation:first:targets = [</World/Body>{extra}]
    custom uniform timecode idtx:animation:second:start = 0
    custom uniform timecode idtx:animation:second:end = 24
    custom rel idtx:animation:second:targets = [</World/Other>{extra}]
"#);
        for name in ["Body", "Other", "Shared"] {
            text.push_str(&format!(r#"
    def Cube "{name}" {{
        double3 xformOp:translate.timeSamples = {{0: (0,0,0), 24: (24,0,0)}}
        uniform token[] xformOpOrder = ["xformOp:translate"]
    }}
"#));
        }
        text.push_str("}\n");
        std::fs::write(&path, text).unwrap();
        let (device, queue) = gpu();
        let mut session = StudioSession::open_with_gpu(&path, device, queue, [64, 64],
            TextureDecodeConfig::FULL_RESOLUTION, RenderWorldUnitScale::METRE).unwrap();
        session.tick_animation(0.0).unwrap();
        session.control_clip("/World", "first", ClipTransport::Seek(12.0)).unwrap();
        session.tick_animation(0.0).unwrap();
        session.prepare_presentation(1.0);
        assert_eq!(rendered_matrix(&session, "/World/Body").w_axis.x, 12.0);
        session.control_clip("/World", "second", ClipTransport::Seek(6.0)).unwrap();
        session.tick_animation(0.0).unwrap();
        session.prepare_presentation(1.0);
        for (name, expected) in [("Body", 0.0), ("Other", 6.0), ("Shared", if overlapping { 6.0 } else { 0.0 })] {
            let path = format!("/World/{name}");
            let entity = session.hydrator.entity_for_path(&path).unwrap();
            assert_eq!(session.world().get::<WorldTransform>(entity).unwrap().matrix.w_axis.x, expected, "{path}");
            assert_eq!(rendered_matrix(&session, &path).w_axis.x, expected, "{path}");
        }
        assert!(!session.clip_player_state("/World").iter().find(|h| h.clip == "first").unwrap().independent);
    }
}

#[test]
#[ignore = "requires OpenUSD and headless GPU"]
fn idle_animation_is_gated_and_late_reference_clips_refresh_the_sampling_cache() {
    idtx_usd_extension::install().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut last = None;
    for count in [100, 5_000, 20_000] {
        let path = dir.path().join(format!("static{count}.usda"));
        let mut text = String::from("#usda 1.0\n(metersPerUnit = 1\n upAxis = \"Y\")\ndef Xform \"World\" {\n");
        for i in 0..count { text.push_str(&format!("def Xform \"Static{i}\" {{}}\n")); }
        text.push_str("}\n");
        std::fs::write(&path, text).unwrap();
        let (device, queue) = gpu();
        let mut session = StudioSession::open_with_gpu(&path, device, queue, [32, 32],
            TextureDecodeConfig::FULL_RESOLUTION, RenderWorldUnitScale::METRE).unwrap();
        session.tick_animation(0.0).unwrap();
        let mut times = Vec::new();
        for _ in 0..120 {
            let start = std::time::Instant::now();
            session.tick_animation(1. / 90.).unwrap();
            times.push(start.elapsed());
        }
        times.sort_unstable();
        eprintln!("idle animation / {count} static prims: p50={:?}, p95={:?}", times[60], times[114]);
        assert_eq!(session.animation_sampling.rebuilds, 0, "empty animation should not build sampling indices");
        last = Some(session);
    }
    let mut session = last.unwrap();
    let actor = dir.path().join("actor.usda");
    std::fs::write(&actor, r#"#usda 1.0
def Xform "Actor" {
    custom uniform int idtx:animation:contractVersion = 1
    custom uniform token[] idtx:animation:clipNames = ["move"]
    custom uniform timecode idtx:animation:move:start = 0
    custom uniform timecode idtx:animation:move:end = 24
    custom rel idtx:animation:move:targets = </Actor/Body>
    def Cube "Body" {
        double3 xformOp:translate.timeSamples = {0: (0,0,0), 24: (24,0,0)}
        uniform token[] xformOpOrder = ["xformOp:translate"]
    }
}
"#).unwrap();
    session.service.spawn_session_reference("/World/Actor", actor.to_str().unwrap(), "/Actor",
        Mat4::IDENTITY.to_cols_array().map(f64::from), "{}", &[]).unwrap();
    session.tick().unwrap();
    session.control_clip("/World/Actor", "move", ClipTransport::Seek(12.0)).unwrap();
    session.tick_animation(0.0).unwrap();
    let body = session.hydrator.entity_for_path("/World/Actor/Body").unwrap();
    assert_eq!(session.world().get::<WorldTransform>(body).unwrap().matrix.w_axis.x, 12.0);
    let rebuilds = session.animation_sampling.rebuilds;
    assert!(rebuilds > 0);
    for _ in 0..120 { session.tick_animation(0.0).unwrap(); }
    assert_eq!(session.animation_sampling.rebuilds, rebuilds, "quiet active clips must reuse classifications/membership");
    session.service.mutate_session_prim("/World/Actor", "", true).unwrap();
    session.tick().unwrap();
    session.tick_animation(0.0).unwrap();
    assert!(session.clip_owned_prims().is_empty(), "removed ownership must invalidate cached descendants");
}

#[test]
#[ignore = "requires OpenUSD and headless GPU"]
fn animated_ancestors_preserve_independent_clips_and_warm_render_matrices() {
    idtx_usd_extension::install().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("actors.usda");
    let mut text = String::from(r#"#usda 1.0
(
    defaultPrim = "World"
    timeCodesPerSecond = 24
    startTimeCode = 0
    endTimeCode = 24
    metersPerUnit = 1
    upAxis = "Y"
)
def Xform "World" {
    double3 xformOp:translate.timeSamples = {0: (0,0,0), 24: (24,0,0)}
    uniform token[] xformOpOrder = ["xformOp:translate"]
    def Cube "Unowned" {
        double size = 9
    }
"#);
    for (actor, size) in [("A", 1), ("B", 2)] {
        text.push_str(&format!(r#"
    def Xform "{actor}" {{
        custom uniform int idtx:animation:contractVersion = 1
        custom uniform token[] idtx:animation:clipNames = ["move"]
        custom uniform timecode idtx:animation:move:start = 0
        custom uniform timecode idtx:animation:move:end = 24
        custom rel idtx:animation:move:targets = </World/{actor}/Body>
        def Xform "Body" {{
            double3 xformOp:translate.timeSamples = {{0: (0,0,0), 24: (24,0,0)}}
            uniform token[] xformOpOrder = ["xformOp:translate"]
            def Cube "Mesh" {{
                double size = {size}
            }}
            def Sphere "Reset" {{
                double radius = {size}
                double3 xformOp:translate = (5,0,0)
                uniform token[] xformOpOrder = ["!resetXformStack!", "xformOp:translate"]
            }}
        }}
    }}
"#));
    }
    text.push_str("}\n");
    std::fs::write(&path, text).unwrap();
    let (device, queue) = gpu();
    let mut session = StudioSession::open_with_gpu(&path, device, queue, [64, 64],
        TextureDecodeConfig::FULL_RESOLUTION, RenderWorldUnitScale::METRE).unwrap();
    let before = session.root_layer_snapshot().unwrap();
    session.tick_animation(0.0).unwrap();
    session.control_clip("/World/A", "move", ClipTransport::Seek(12.0)).unwrap();
    session.control_clip("/World/B", "move", ClipTransport::SetSpeed(0.5)).unwrap();
    session.control_clip("/World/B", "move", ClipTransport::Play).unwrap();
    session.apply_playback_request(idtx_scene::PlaybackRequest::Play);
    let mut oracle = StageService::open(&path).unwrap();
    let mut serial = None;
    let mut placement_tc: f64 = 0.0;
    for dt in [0.25, 0.25, 0.0, 0.125] {
        placement_tc += dt * 24.0;
        session.tick_animation(dt).unwrap();
        session.prepare_presentation(1.0);
        let current_serial = session.last_snapshot.as_ref().unwrap().serial;
        if let Some(serial) = serial { assert_eq!(current_serial, serial, "warm clip updates must not re-extract"); }
        serial = Some(current_serial);
        for (actor, local_tc) in [("A", 12.0), ("B", placement_tc * 0.5)] {
            let owner = format!("/World/{actor}");
            let clip = oracle.animation_clips(&owner).unwrap().remove(0);
            let fresh = oracle.sample_animation_clip_with_placement(&clip, local_tc, placement_tc, false).unwrap();
            for name in ["Mesh", "Reset"] {
                let prim_path = format!("{owner}/Body/{name}");
                let prim = oracle.prim_at_path(&prim_path).unwrap();
                let record = fresh.transforms.iter().find(|record| record.prim == prim).unwrap();
                let expected = Mat4::from_cols_array(&record.world_matrix);
                let entity = session.hydrator.entity_for_path(&prim_path).unwrap();
                let actual = session.world().get::<WorldTransform>(entity).unwrap().matrix;
                assert!(actual.abs_diff_eq(expected, 1e-5), "{prim_path}: ECS {actual:?} != native clip {expected:?}");
                assert!(rendered_matrix(&session, &prim_path).abs_diff_eq(expected, 1e-5), "rendered pose differs at {prim_path}");
                let x = if name == "Reset" { 5.0 } else { (placement_tc + local_tc) as f32 };
                assert!((actual.w_axis.x - x).abs() < 1e-5);
            }
            assert!(session.clip_player_state(&owner).iter().all(|head| head.error.is_empty()));
        }
        assert!((rendered_matrix(&session, "/World/Unowned").w_axis.x - placement_tc as f32).abs() < 1e-5);
    }
    assert_eq!(session.root_layer_snapshot().unwrap(), before);
}

#[test]
#[ignore = "requires OpenUSD and headless GPU"]
fn inherited_skeletal_timelines_keep_warm_snapshots_with_independent_clocks_and_placement() {
    idtx_usd_extension::install().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("skeletal-timelines.usda");
    let actor = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/animation-playback/actor.usda");
    let mut text = String::from(r#"#usda 1.0
(timeCodesPerSecond = 24
 metersPerUnit = 1
 upAxis = "Y"
 startTimeCode = 0
 endTimeCode = 24)
def Xform "World" {
    double3 xformOp:translate.timeSamples = {0: (0,0,0), 24: (24,0,0)}
    uniform token[] xformOpOrder = ["xformOp:translate"]
    def Xform "GazeMarker" {}
"#);
    for (name, source) in [("Inherited", "[]"), ("Explicit", "</World/Explicit/Rig/Idle>")] {
        text.push_str(&format!(r#"
    def Xform "{name}" (prepend references = @{actor}@) {{
        custom rel idtx:animation:idle:source = {source}
        custom uniform bool idtx:animation:idle:autoPlay = false
        over "Rig" {{
            def Cube "Accessory" {{
                double size = 0.1
            }}
            def Cube "Reset" {{
                double size = 0.2
                double3 xformOp:translate = (5,0,0)
                uniform token[] xformOpOrder = ["!resetXformStack!", "xformOp:translate"]
            }}
        }}
    }}
"#, actor = actor.display()));
    }
    text.push_str("}\n");
    std::fs::write(&path, text).unwrap();
    let (device, queue) = gpu();
    let mut session = StudioSession::open_with_gpu(&path, device, queue, [64, 64],
        TextureDecodeConfig::FULL_RESOLUTION, RenderWorldUnitScale::METRE).unwrap();
    session.service.author_session_transform("/World/GazeMarker", Mat4::IDENTITY.to_cols_array().map(f64::from)).unwrap();
    session.tick().unwrap();
    session.tick_animation(0.0).unwrap();
    session.control_clip("/World/Inherited", "idle", ClipTransport::Play).unwrap();
    session.control_clip("/World/Explicit", "idle", ClipTransport::SetSpeed(0.5)).unwrap();
    session.control_clip("/World/Explicit", "idle", ClipTransport::Play).unwrap();
    session.apply_playback_request(idtx_scene::PlaybackRequest::Play);
    session.tick_animation(0.0).unwrap();
    session.prepare_presentation(1.0);
    let mut serial = session.last_snapshot.as_ref().unwrap().serial;
    let mesh_serials: Vec<_> = session.last_snapshot.as_ref().unwrap().meshes.iter()
        .map(|m| (m.prim_path.clone(), m.mesh.serial)).collect();
    let mut oracle = StageService::open(&path).unwrap();
    let mut placement_tc: f64 = 0.0;
    for frame in 1..=8 {
        // Real runtime traffic: unrelated USD writes must not make a warmed
        // bone-only clip take full hydration/extraction again.
        session.service.author_session_transform("/World/GazeMarker",
            Mat4::from_translation(Vec3::new(frame as f32, 0.0, 0.0)).to_cols_array().map(f64::from)).unwrap();
        session.tick().unwrap();
        if frame == 5 { session.control_clip("/World/Inherited", "idle", ClipTransport::Pause).unwrap(); }
        // Pause acquires ownership and requests one initial sample by contract.
        let initial = frame == 5;
        placement_tc += 0.25;
        #[cfg(feature = "collision-metrics")]
        let refits = session.world().get_resource::<idtx_scene::CollisionBvh>().unwrap().metrics().refits;
        session.tick_animation(1.0 / 96.0).unwrap();
        #[cfg(feature = "collision-metrics")]
        assert_eq!(session.world().get_resource::<idtx_scene::CollisionBvh>().unwrap().metrics().refits, refits + 1,
            "both clips share one scoped BVH refit");
        let maintenance = session.prepare_presentation(1.0);
        if initial {
            assert!(maintenance.extracted, "transport's initial sample must still be full");
            serial = session.last_snapshot.as_ref().unwrap().serial;
        } else {
            assert!(!maintenance.extracted, "bone-only frame {frame} must use palette/matrix patches");
            assert_eq!(session.last_snapshot.as_ref().unwrap().serial, serial);
        }
        for (path, serial) in &mesh_serials {
            assert_eq!(session.last_snapshot.as_ref().unwrap().meshes.iter()
                .find(|m| &m.prim_path == path).unwrap().mesh.serial, *serial);
        }
        for (name, tc) in [("Inherited", placement_tc.min(1.0)), ("Explicit", placement_tc * 0.5)] {
            let owner = format!("/World/{name}");
            let clip = oracle.animation_clips(&owner).unwrap().remove(0);
            let full = oracle.sample_animation_clip_with_placement(&clip, tc, placement_tc, false).unwrap();
            let skeleton = session.hydrator.entity_for_path(&format!("{owner}/Rig/Skeleton")).unwrap();
            let pose = &session.world().get::<idtx_scene::SkeletonPoseComp>(skeleton).unwrap().record;
            assert_eq!(pose.skinning_transforms, full.skeleton_poses[0].skinning_transforms);
            assert_eq!(pose.skeleton_world_transform, full.skeleton_poses[0].skeleton_world_transform);
            for (child, x) in [("Accessory", placement_tc as f32), ("Reset", 5.0)] {
                let actual = rendered_matrix(&session, &format!("{owner}/Rig/{child}")).w_axis.x;
                assert!((actual - x).abs() < 1e-5, "frame {frame} {owner}/{child}: {actual} != {x}");
                #[cfg(feature = "collision-bvh")]
                {
                    let entity = session.hydrator.entity_for_path(&format!("{owner}/Rig/{child}")).unwrap();
                    let candidates = session.world().get_resource::<idtx_scene::CollisionBvh>().unwrap()
                        .query_ray(Vec3::new(x, -0.025, 0.5), Vec3::NEG_Z, 1.0);
                    assert!(candidates.iter().any(|(e, _)| *e == entity), "moved accessory must remain pickable");
                }
            }
            let mesh = session.hydrator.entity_for_path(&format!("{owner}/Rig/Triangle")).unwrap();
            let bounds = session.world().get::<idtx_scene::BoundsComp>(mesh).unwrap();
            let expected = full.bounds.iter().find(|b| oracle.path_for(b.prim)
                .is_some_and(|p| p.ends_with("/Triangle"))).unwrap();
            assert!(Vec3::from(bounds.minimum).abs_diff_eq(expected.minimum.into(), 1e-5));
            assert!(Vec3::from(bounds.maximum).abs_diff_eq(expected.maximum.into(), 1e-5));
        }
    }
}

#[test]
#[ignore = "requires OpenUSD and headless GPU"]
fn inherited_skeletal_timelines_retain_full_sampling_for_geometry_transforms_and_cpu_skinning() {
    idtx_usd_extension::install().unwrap();
    let actor = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/animation-playback/actor.usda");
    for (name, edits) in [
        ("points", r#"over "Triangle" {
            point3f[] points.timeSamples = {0: [(0,0,0), (1,0,0), (0,1,0)], 24: [(0,0,0), (3,0,0), (0,1,0)]}
        }"#),
        ("transform", r#"double3 xformOp:translate.timeSamples = {0: (0,0,0), 24: (0,4,0)}
            uniform token[] xformOpOrder = ["xformOp:translate"]"#),
        ("cpu", r#"over "Triangle" {
            uniform token primvars:skel:skinningMethod = "dualQuaternion"
        }"#),
        ("instancer", r#"def PointInstancer "Instances" {
            rel prototypes = </Actor/Rig/Instances/Proto>
            int[] protoIndices = [0]
            point3f[] positions = [(0,0,0)]
            float3[] scales.timeSamples = {0: [(1,1,1)], 24: [(3,3,3)]}
            def Cube "Proto" {}
        }"#),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(format!("{name}.usda"));
        std::fs::write(&path, format!(r#"#usda 1.0
(timeCodesPerSecond = 24)
def Xform "Actor" (prepend references = @{actor}@) {{
    custom rel idtx:animation:idle:source = []
    custom uniform bool idtx:animation:idle:autoPlay = false
    over "Rig" {{
        {edits}
    }}
}}
"#, actor = actor.display())).unwrap();
        let (device, queue) = gpu();
        let mut session = StudioSession::open_with_gpu(&path, device, queue, [32, 32],
            TextureDecodeConfig::FULL_RESOLUTION, RenderWorldUnitScale::METRE).unwrap();
        session.tick_animation(0.0).unwrap();
        session.control_clip("/Actor", "idle", ClipTransport::Play).unwrap();
        session.tick_animation(0.0).unwrap();
        session.prepare_presentation(1.0);
        session.tick_animation(0.25).unwrap();
        assert!(session.prepare_presentation(1.0).extracted, "{name} requires a full sample");
        let mesh = session.hydrator.entity_for_path("/Actor/Rig/Triangle").unwrap();
        match name {
            "points" => assert!((session.world().get::<idtx_scene::MeshComp>(mesh).unwrap().points[1][0] - 1.5).abs() < 1e-5),
            "transform" => assert!((session.world().get::<WorldTransform>(mesh).unwrap().matrix.w_axis.y - 1.0).abs() < 1e-5),
            "instancer" => {
                let entity = session.hydrator.entity_for_path("/Actor/Rig/Instances").unwrap();
                let instances = session.world().get::<idtx_scene::PointInstancerComp>(entity).unwrap();
                assert!((instances.transforms[0][0] - 1.5).abs() < 1e-5);
            }
            _ => assert_eq!(session.world().get::<idtx_scene::SkinBindingComp>(mesh).unwrap().record.execution,
                idtx_usd::SkinningExecution::CpuOpenUsd),
        }
    }
}

/// Optional reproduction against Cabbage's generated USDZ timeline wrappers.
/// Source assets stay read-only; only the temporary containing stage is authored.
#[test]
#[ignore = "requires OpenUSD, headless GPU and IDTX_ANIMATION_TEMPLATE_DIR"]
fn imported_skeletal_timelines_keep_real_asset_geometry_warm() {
    idtx_usd_extension::install().unwrap();
    let templates = std::path::PathBuf::from(std::env::var("IDTX_ANIMATION_TEMPLATE_DIR").unwrap());
    let mut paths: Vec<_> = std::fs::read_dir(templates).unwrap().map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|ext| ext == "usda")).collect();
    paths.sort();
    assert_eq!(paths.len(), 2, "use the biplane + drummer wrapper directory");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("two-imported-timelines.usda");
    let mut text = String::from("#usda 1.0\n(metersPerUnit = 1\n upAxis = \"Y\"\n timeCodesPerSecond = 24)\ndef Xform \"World\" {\n");
    for (i, template) in paths.iter().enumerate() {
        text.push_str(&format!("def Xform \"Actor{i}\" (prepend references = @{}@) {{}}\n", template.display()));
    }
    text.push_str("}\n");
    std::fs::write(&path, text).unwrap();
    let (device, queue) = gpu();
    let mut session = StudioSession::open_with_gpu(&path, device, queue, [64, 64],
        TextureDecodeConfig::FULL_RESOLUTION, RenderWorldUnitScale::METRE).unwrap();
    session.tick_animation(0.0).unwrap();
    for i in 0..2 {
        session.control_clip(&format!("/World/Actor{i}"), "cabbage_timeline", ClipTransport::Play).unwrap();
    }
    session.tick_animation(0.0).unwrap();
    session.prepare_presentation(1.0);
    let serial = session.last_snapshot.as_ref().unwrap().serial;
    let meshes: Vec<_> = session.last_snapshot.as_ref().unwrap().meshes.iter()
        .map(|m| (m.prim_path.clone(), m.mesh.serial)).collect();
    assert!(meshes.len() >= 56);
    let mut times = Vec::new();
    for _ in 0..60 {
        let start = std::time::Instant::now();
        session.tick_animation(1.0 / 90.0).unwrap();
        assert!(!session.prepare_presentation(1.0).extracted);
        times.push(start.elapsed());
        let snapshot = session.last_snapshot.as_ref().unwrap();
        assert_eq!(snapshot.serial, serial);
        for (path, mesh_serial) in &meshes {
            assert_eq!(snapshot.meshes.iter().find(|m| &m.prim_path == path).unwrap().mesh.serial, *mesh_serial);
        }
    }
    times.sort_unstable();
    eprintln!("biplane + drummer, {} meshes, animation + snapshot CPU: p50={:?}, p95={:?}; 0 warm full extracts",
        meshes.len(), times[30], times[57]);
}
