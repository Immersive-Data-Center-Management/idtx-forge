//! Backend-free reproduction of a local palm-menu redraw after shared edits.
//! Uses the production inbound edit, private payload, guest edit and render paths.
use super::*;
use glam::{Mat4, Quat, Vec3};
use idtx_behavior::{SessionEditCommand, SessionEditOp, entity_to_wire};
use idtx_scene::WorldTransform;

fn edit(session: &StudioSession, path: &str, op: SessionEditOp) -> SessionEditCommand {
    SessionEditCommand {
        target: entity_to_wire(session.hydrator.entity_for_path(path).unwrap()), op,
    }
}

fn vertices(session: &StudioSession, path: &str) -> Vec<Vec3> {
    let mesh = session.last_snapshot.as_ref().unwrap().meshes.iter()
        .find(|mesh| mesh.prim_path == path).unwrap();
    mesh.mesh.positions.iter().map(|p| mesh.world_matrix.transform_point3(Vec3::from(*p))).collect()
}

#[test]
#[ignore = "requires OpenUSD link + headless GPU; no Core server or credentials"]
fn local_palm_menu_redraw_preserves_transformed_shared_primitives() {
    let temp = tempfile::tempdir().unwrap();
    idtx_usd_resolver_http::install(&temp.path().join("cache")).unwrap();
    idtx_usd_extension::install().unwrap();
    let source = temp.path().join("remote.usda");
    std::fs::write(&source, "#usda 1.0\n(defaultPrim = \"World\"\nmetersPerUnit = 1\nupAxis = \"Y\")\ndef Xform \"World\" {}\n").unwrap();
    let base = StageService::open(&source).unwrap();
    let mut replica = base.private_replica().unwrap();
    let shapes = ["Cube", "Sphere", "Cylinder", "Cone"];
    for (index, name) in shapes.iter().enumerate() {
        let initial = Mat4::from_scale_rotation_translation(Vec3::splat(0.25),
            if index >= 2 { Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2) } else { Quat::IDENTITY },
            Vec3::new(index as f32 - 1.5, 0.25, -2.0));
        apply(&mut replica, &format!("/World/{name}"), &RemoteEditKind::CreatePrim {
            type_name: (*name).into(), size: Some(2.0), height: Some(2.0), radius: Some(1.0),
            axis: None, width: None, length: None,
            world: Some(RemoteWorldTransform::Matrix(initial.to_cols_array().map(f64::from))),
            attributes: Vec::new(),
        }).unwrap();
    }
    let fixture = temp.path().join("workspace.usda");
    std::fs::write(&fixture, r#"#usda 1.0
(defaultPrim = "World"
 metersPerUnit = 1
 upAxis = "Y")
def Xform "World" {
    def Xform "Shared" {}
    def Cube "Local" {
        double3 xformOp:translate = (-3, 1, -2)
        uniform token[] xformOpOrder = ["xformOp:translate"]
    }
    def IdtxWidgetPanel "PalmMenu" {
        token visibility = "invisible"
        float2 idtx:widget:size = (0.32, 0.32)
        int2 idtx:widget:resolution = (128, 128)
        def IdtxWidgetButton "Create" {
            string idtx:widget:label = "Create prim"
        }
        def IdtxWidgetFieldString "_Refresh" {
            token visibility = "invisible"
            string idtx:widget:value = "0"
        }
    }
}
"#).unwrap();
    let (device, queue) = pollster::block_on(async {
        wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle())
            .request_adapter(&wgpu::RequestAdapterOptions::default()).await.unwrap()
            .request_device(&wgpu::DeviceDescriptor::default()).await.unwrap()
    });
    let mut session = StudioSession::open_with_gpu(&fixture, device, queue, [64, 64],
        crate::TextureDecodeConfig::FULL_RESOLUTION, crate::RenderWorldUnitScale::METRE).unwrap();
    let local_source = session.root_layer_snapshot().unwrap();
    session.service.set_embedded_payload("/World/Shared", &replica.metadata().root_identifier, "/World").unwrap();
    session.tick().unwrap();
    session.prepare_presentation(1.0);
    let serial = session.last_snapshot.as_ref().unwrap().serial;
    for (index, name) in shapes.iter().enumerate() {
        let transformed = Mat4::from_scale_rotation_translation(
            Vec3::new(0.3, 0.45, 0.6), Quat::from_rotation_y(0.3) * Quat::from_rotation_x(-0.7),
            Vec3::new(index as f32 - 1.0, 0.8, -2.5));
        apply(&mut replica, &format!("/World/{name}"),
            &RemoteEditKind::Matrix(transformed.to_cols_array().map(f64::from))).unwrap();
    }
    session.tick().unwrap();
    assert!(!session.prepare_presentation(1.0).extracted, "exercise the warm transform-only path");
    assert_eq!(session.last_snapshot.as_ref().unwrap().serial, serial);
    let replica_source = replica.root_layer_text().unwrap();
    let paths: Vec<_> = shapes.iter().map(|name| format!("/World/Shared/{name}"))
        .chain(std::iter::once("/World/Local".into())).collect();
    let before: Vec<_> = paths.iter().map(|path| {
        let entity = session.hydrator.entity_for_path(path).unwrap();
        (session.get_local_transform_f64(path).unwrap(),
            session.hydrator.world().get::<WorldTransform>(entity).unwrap().matrix,
            vertices(&session, path))
    }).collect();

    for cycle in 0..3 {
        // Opening, following the palm, refreshing the hidden field and closing
        // are the exact deferred StageEdit operations issued by the application.
        let menu = "/World/PalmMenu";
        for visible in [true, false] {
            let edits = [edit(&session, menu, SessionEditOp::SetVisibility(visible)),
                edit(&session, menu, SessionEditOp::SetTransform(idtx_behavior_abi::Xform::from_trs(
                    Vec3::new(0.26, 1.2, -0.5), Quat::from_rotation_y(cycle as f32 * 0.2), Vec3::ONE)))];
            session.apply_session_edits(&edits);
            assert!(session.prepare_presentation(1.0).extracted, "visibility must exercise a full redraw");
            assert_eq!(session.last_snapshot.as_ref().unwrap().widget_panels.iter()
                .any(|panel| panel.prim_path == menu), visible);
            session.apply_guest_widget_value_edit_for_test(menu, "_Refresh", &cycle.to_string());
            session.prepare_presentation(1.0);
            for (path, (usd, ecs, rendered)) in paths.iter().zip(&before) {
                assert_eq!(&session.get_local_transform_f64(path).unwrap(), usd, "USD changed: {path}");
                let entity = session.hydrator.entity_for_path(path).unwrap();
                assert_eq!(&session.hydrator.world().get::<WorldTransform>(entity).unwrap().matrix, ecs);
                let after = vertices(&session, path);
                assert_eq!(after.len(), rendered.len());
                assert!(after.iter().zip(rendered).all(|(a, b)| a.abs_diff_eq(*b, 0.00001)),
                    "opening/closing the local palm menu changed rendered geometry: {path}");
            }
        }
    }
    assert_eq!(session.root_layer_snapshot().unwrap(), local_source);
    assert_eq!(replica.root_layer_text().unwrap(), replica_source);
}
