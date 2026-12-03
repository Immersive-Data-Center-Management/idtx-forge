//! Real USD composition, coordinate conversion, body ownership and sampling.
use super::*;
use glam::{Mat4, Quat, Vec3};
use idtx_scene::{CollisionBodyComp, PrimNode, WorldTransform};

const CLIP: &str = "__idtx_asset_timeline";

fn matrix(session: &StudioSession, path: &str) -> Mat4 {
    let entity = session.hydrator.entity_for_path(path).unwrap();
    session.world().get::<WorldTransform>(entity).unwrap().matrix
}

#[test]
#[ignore = "requires OpenUSD and headless GPU; no backend or credentials"]
fn shared_asset_payload_schema_units_and_instance_playback_survive_flattened_rejoin() {
    idtx_usd_extension::install().unwrap();
    let dir = tempfile::tempdir().unwrap();
    idtx_usd_resolver_http::install(&dir.path().join("cache")).unwrap();
    let asset = dir.path().join("asset.usda");
    let source = r#"#usda 1.0
(defaultPrim = "Model"
 metersPerUnit = 1
 upAxis = "Y"
 timeCodesPerSecond = 60)
def Xform "Model" {
    def Xform "NestedBody" (prepend apiSchemas = ["IdtxCollisionBodyAPI"]) {
        def Cube "Mesh" (prepend apiSchemas = ["PhysicsCollisionAPI", "IdtxCollisionAPI"]) {
            double size = 0.4
            double3 xformOp:translate.timeSamples = {0: (0,0,0), 60: (1,0,0)}
            uniform token[] xformOpOrder = ["xformOp:translate"]
        }
    }
}
"#;
    std::fs::write(&asset, source).unwrap();
    let remote = dir.path().join("remote.usda");
    let remote_source = "#usda 1.0\n(defaultPrim = \"World\"\nmetersPerUnit = 0.01\nupAxis = \"Z\")\ndef Xform \"World\" {}\n";
    std::fs::write(&remote, remote_source).unwrap();
    let base = StageService::open(&remote).unwrap();
    let mut replica = base.private_replica().unwrap();
    for (name, x) in [("A", 0.0), ("B", 200.0)] {
        let pose = Mat4::from_scale_rotation_translation(Vec3::splat(100.0),
            Quat::from_rotation_x(std::f32::consts::FRAC_PI_2), Vec3::new(x, 0.0, 100.0));
        apply(&mut replica, &format!("/World/{name}"), &RemoteEditKind::CreatePrim {
            type_name: "Xform".into(), size: None, height: None, radius: None, axis: None,
            width: None, length: None, world: Some(RemoteWorldTransform::Matrix(pose.to_cols_array().map(f64::from))),
            attributes: Vec::new(),
        }).unwrap();
        apply(&mut replica, &format!("/World/{name}/Payload"), &RemoteEditKind::CreateReference {
            as_payload: true, reference_path: asset.to_string_lossy().into_owned(),
            world: Some(RemoteWorldTransform::Matrix(Mat4::IDENTITY.to_cols_array().map(f64::from))),
            attributes: Vec::new(),
        }).unwrap();
        apply(&mut replica, &format!("/World/{name}"), &RemoteEditKind::SetApiSchemas {
            operations: vec![idtx_collab::proto::ApiSchemaListOperation {
                r#type: idtx_collab::proto::ApiSchemaListOpType::Appended as i32,
                schemas: vec!["IdtxCollisionBodyAPI".into()],
            }], replace: false,
        }).unwrap();
    }
    let accepted = replica.root_layer_text().unwrap();
    assert!(accepted.contains("payload"));
    let (device, queue) = pollster::block_on(async {
        wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle())
            .request_adapter(&wgpu::RequestAdapterOptions::default()).await.unwrap()
            .request_device(&wgpu::DeviceDescriptor::default()).await.unwrap()
    });
    for flattened in [false, true] {
        let flattened_base = flattened.then(|| replica.private_replica().unwrap());
        let layer = flattened_base.as_ref().unwrap_or(&replica).metadata().root_identifier.clone();
        let path = dir.path().join(format!("workspace-{flattened}.usda"));
        std::fs::write(&path, "#usda 1.0\n(defaultPrim = \"World\"\nmetersPerUnit = 1\nupAxis = \"Y\")\ndef Xform \"World\" {\ndef Xform \"Shared\" {}\n}\n").unwrap();
        let mut session = StudioSession::open_with_gpu(&path, device.clone(), queue.clone(), [32, 32],
            crate::TextureDecodeConfig::FULL_RESOLUTION, crate::RenderWorldUnitScale::METRE).unwrap();
        let local_source = session.root_layer_snapshot().unwrap();
        session.service.set_embedded_payload("/World/Shared", &layer, "/World").unwrap();
        let mut domains = idtx_behavior::domains::ProtectedDomains::default();
        domains.protect("/World/Shared").unwrap();
        session.world_mut().insert_resource(domains);
        session.tick().unwrap();
        session.tick_animation(0.0).unwrap();
        let a = "/World/Shared/A";
        let b = "/World/Shared/B";
        let body = session.hydrator.entity_for_path(a).unwrap();
        assert!(session.world().get::<CollisionBodyComp>(body).is_some());
        let before = matrix(&session, a);
        assert!(before.w_axis.truncate().abs_diff_eq(Vec3::Y, 1e-5));
        assert!(before.transform_vector3(Vec3::Y).abs_diff_eq(Vec3::Y, 1e-5));
        let status: Value = serde_json::from_slice(&crate::animation_playback::status_json(session.world(), body, CLIP).unwrap()).unwrap();
        assert_eq!(status["start"], 0.0); assert_eq!(status["end"], 24.0, "source frame rate composes to workspace time codes");
        let a_mesh = format!("{a}/Payload/NestedBody/Mesh");
        let b_mesh = format!("{b}/Payload/NestedBody/Mesh");
        let peer = matrix(&session, &b_mesh);
        session.control_clip(a, CLIP, idtx_scene::playback::ClipTransport::Play).unwrap();
        session.tick_animation(0.25).unwrap();
        assert!((matrix(&session, &a_mesh).w_axis.x - 0.25).abs() < 1e-4);
        assert_eq!(matrix(&session, a), before, "animation cannot own the placement Xform");
        assert_eq!(matrix(&session, &b_mesh), peer, "another occurrence remains idle");
        session.control_clip(a, CLIP, idtx_scene::playback::ClipTransport::Stop).unwrap();
        session.tick_animation(0.0).unwrap();
        let stopped = matrix(&session, &a_mesh);
        assert!(stopped.w_axis.x.abs() < 1e-4);
        session.tick_animation(0.25).unwrap();
        assert_eq!(matrix(&session, &a_mesh), stopped);
        assert!(session.control_clip("/World/Shared", CLIP, idtx_scene::playback::ClipTransport::Play).is_err());
        assert!(session.service.author_session_transform(a, Mat4::IDENTITY.to_cols_array().map(f64::from)).is_err());
        assert_eq!(session.root_layer_snapshot().unwrap(), local_source);
        assert_eq!(replica.root_layer_text().unwrap(), accepted);
        assert!(session.world().iter_entities().any(|e| e.get::<PrimNode>().is_some_and(|node| node.path == a_mesh)));
    }
    assert_eq!(std::fs::read_to_string(&asset).unwrap(), source);
    assert_eq!(std::fs::read_to_string(&remote).unwrap(), remote_source);
}
