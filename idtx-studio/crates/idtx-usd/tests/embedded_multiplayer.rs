//! Native composition contracts: a replica is retained, unique and transient.
#![cfg(feature = "authoring")]
use idtx_usd::{StageService, StructuralCommand};

fn fixture(dir: &std::path::Path, name: &str, text: &str) -> StageService {
    let file = dir.join(name);
    std::fs::write(&file, text.replace('{', "{\n").replace('}', "\n}\n")).unwrap();
    StageService::open_with_session(file, "", true).unwrap()
}

#[test]
fn private_payload_is_live_isolated_protected_and_not_saved() {
    let dir = tempfile::tempdir().unwrap();
    let base = fixture(
        dir.path(),
        "base.usda",
        "#usda 1.0\n(defaultPrim = \"World\")\ndef Xform \"World\" { def Cube \"Box\" {} }\n",
    );
    let mut a = base.private_replica().unwrap();
    let b = base.private_replica().unwrap();
    assert_ne!(a.metadata().root_identifier, b.metadata().root_identifier);
    let mut workspace = fixture(
        dir.path(),
        "local.usda",
        "#usda 1.0\n(defaultPrim = \"World\")\ndef Xform \"World\" { def Xform \"Shared\" {} def Cube \"Local\" {} }\n",
    );
    let before = workspace.root_layer_text().unwrap();
    workspace
        .set_embedded_payload("/World/Shared", &a.metadata().root_identifier, "/World")
        .unwrap();
    workspace.project_topology().unwrap();
    assert!(workspace.prim_at_path("/World/Shared/Box").is_some());
    // The mount and every ancestor are immutable even through native APIs.
    let identity = glam::Mat4::IDENTITY.to_cols_array().map(f64::from);
    for path in ["/World", "/World/Shared", "/World/Shared/Box"] {
        assert!(workspace.author_session_transform(path, identity).is_err());
        assert!(
            workspace
                .apply_structural_command(&StructuralCommand::SetActive {
                    path: path.into(),
                    active: false
                })
                .is_err()
        );
    }
    workspace
        .author_session_transform("/World/Local", identity)
        .unwrap();
    a.reconcile_root_prim("/World/PeerCube", "Cube", "", false)
        .unwrap();
    workspace.project_topology().unwrap();
    assert!(workspace.prim_at_path("/World/Shared/PeerCube").is_some());
    assert!(b.prim_at_path("/World/PeerCube").is_none());
    assert!(base.prim_at_path("/World/PeerCube").is_none());
    assert_eq!(before, workspace.root_layer_text().unwrap());
    workspace
        .set_embedded_payload("/World/Shared", "", "")
        .unwrap();
    workspace.project_topology().unwrap();
    assert!(workspace.prim_at_path("/World/Shared/Box").is_none());
    assert!(workspace.prim_at_path("/World/Shared").is_some());
    workspace
        .author_session_transform("/World/Shared", identity)
        .unwrap();
    assert_eq!(before, workspace.root_layer_text().unwrap());
}

#[test]
fn mount_converts_remote_centimetres_z_up_and_restores_holder_on_leave() {
    let dir = tempfile::tempdir().unwrap();
    let base = fixture(dir.path(), "centimetres.usda", "#usda 1.0\n(defaultPrim = \"World\"\nmetersPerUnit = 0.01\nupAxis = \"Z\")\ndef Xform \"World\" { def Xform \"Asset\" { double3 xformOp:translate = (0,0,100)\nuniform token[] xformOpOrder = [\"xformOp:translate\"] } }\n");
    let replica = base.private_replica().unwrap();
    let mut workspace = fixture(dir.path(), "metres.usda", "#usda 1.0\n(defaultPrim = \"World\"\nmetersPerUnit = 1\nupAxis = \"Y\")\ndef Xform \"World\" { def Xform \"Shared\" {} }\n");
    let placement = glam::DMat4::from_translation(glam::dvec3(2.0, 0.0, 3.0));
    workspace.author_session_transform("/World/Shared", placement.to_cols_array()).unwrap();
    let before = workspace.root_layer_text().unwrap();
    for _ in 0..2 {
        workspace.set_embedded_payload("/World/Shared", &replica.metadata().root_identifier, "/World").unwrap();
        workspace.project_topology().unwrap();
        let asset = workspace.prim_at_path("/World/Shared/Asset").unwrap();
        let world = glam::DMat4::from_cols_array(&workspace.get_world_transform_f64(asset).unwrap());
        assert!(world.w_axis.truncate().abs_diff_eq(glam::dvec3(2.0, 1.0, 3.0), 1e-8));
        assert!(world.transform_vector3(glam::DVec3::Z).abs_diff_eq(glam::DVec3::Y * 0.01, 1e-8));
        workspace.set_embedded_payload("/World/Shared", "", "").unwrap();
        workspace.project_topology().unwrap();
        let holder = workspace.prim_at_path("/World/Shared").unwrap();
        assert_eq!(workspace.get_local_transform_f64(holder).unwrap(), placement.to_cols_array());
        assert_eq!(workspace.root_layer_text().unwrap(), before);
    }
}

#[test]
fn api_schema_echoes_preserve_bucket_semantics_and_explicit_empty() {
    let dir = tempfile::tempdir().unwrap();
    let mut stage = fixture(dir.path(), "schemas.usda", "#usda 1.0\n(defaultPrim = \"World\")\ndef Xform \"World\" { def Xform \"Asset\" {} }\n");
    let path = "/World/Asset";
    let initial = vec![(3, vec!["PhysicsCollisionAPI".into()]), (4, vec!["IdtxCollisionBodyAPI".into()])];
    stage.apply_sync_api_schemas(path, &initial, true).unwrap();
    assert_eq!(stage.api_schema_operations(path).unwrap(), initial);
    stage.apply_sync_api_schemas(path, &[(5, vec!["PhysicsCollisionAPI".into()])], false).unwrap();
    assert_eq!(stage.api_schema_operations(path).unwrap().len(), 3);
    stage.apply_sync_api_schemas(path, &[(1, vec![])], true).unwrap();
    assert_eq!(stage.api_schema_operations(path).unwrap(), vec![(1, vec![])]);
    stage.apply_sync_api_schemas(path, &[(4, vec!["IdtxCollisionBodyAPI".into()])], false).unwrap();
    assert_eq!(stage.api_schema_operations(path).unwrap(), vec![(4, vec!["IdtxCollisionBodyAPI".into()])]);
}

#[test]
fn remote_executables_and_nonempty_holders_are_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let base = fixture(
        dir.path(),
        "camera.usda",
        "#usda 1.0\n(defaultPrim = \"World\")\ndef Xform \"World\" { def Camera \"Camera\" {} }\n",
    );
    let replica = base.private_replica().unwrap();
    let mut workspace = fixture(
        dir.path(),
        "workspace.usda",
        "#usda 1.0\n(defaultPrim = \"World\")\ndef Xform \"World\" { def Xform \"Shared\" {} }\n",
    );
    assert!(
        workspace
            .set_embedded_payload(
                "/World/Shared",
                &replica.metadata().root_identifier,
                "/World"
            )
            .is_err()
    );
    assert!(
        workspace
            .set_embedded_payload("/World", &replica.metadata().root_identifier, "/World")
            .is_err()
    );
    workspace.project_topology().unwrap();
    assert!(workspace.prim_at_path("/World/Shared/Camera").is_none());
}

#[test]
fn structural_guards_distinguish_property_names_from_namespace_paths() {
    // OpenUSD warnings go to native stderr, so exercise the actual bridge in a
    // child process. A successful property write alone would miss this bug.
    const CHILD: &str = "IDTX_TEST_STRUCTURAL_GUARD_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "structural_guards_distinguish_property_names_from_namespace_paths",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success(),
            "native guard check failed:\n{}\n{stderr}",
            String::from_utf8_lossy(&output.stdout)
        );
        assert!(
            !stderr.contains("Ill-formed SdfPath"),
            "property names and empty layer-edit paths must not be parsed as prim paths:\n{stderr}"
        );
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let base = fixture(
        dir.path(),
        "base.usda",
        "#usda 1.0\n(defaultPrim = \"World\")\ndef Xform \"World\" { def Cube \"Box\" {} }\n",
    );
    let replica = base.private_replica().unwrap();
    let mut workspace = fixture(
        dir.path(),
        "local.usda",
        "#usda 1.0\n(defaultPrim = \"World\")\ndef Xform \"World\" { def Xform \"Shared\" {} def Xform \"Player\" {} def Xform \"Reference\" {} }\n",
    );
    let sublayer = dir.path().join("empty.usda");
    std::fs::write(&sublayer, "#usda 1.0\n").unwrap();
    let sublayer = sublayer.to_string_lossy().into_owned();
    workspace
        .apply_structural_command(&StructuralCommand::AddSublayer {
            asset_path: sublayer.clone(),
        })
        .unwrap();
    workspace
        .apply_structural_command(&StructuralCommand::RemoveSublayer {
            asset_path: sublayer.clone(),
        })
        .unwrap();
    workspace
        .set_embedded_payload(
            "/World/Shared",
            &replica.metadata().root_identifier,
            "/World",
        )
        .unwrap();
    workspace.project_topology().unwrap();

    let player = workspace.prim_at_path("/World/Player").unwrap();
    workspace.set_player_role(player, "local").unwrap();
    workspace.set_player_id(player, "desktop-player").unwrap();
    assert_eq!(
        workspace.read_player_role(player).unwrap().as_deref(),
        Some("local")
    );
    assert_eq!(
        workspace.read_player_id(player).unwrap().as_deref(),
        Some("desktop-player")
    );

    // The asset source /World belongs to a different stage. It must not be
    // mistaken for this workspace's protected mount ancestor /World.
    let reference = workspace.prim_at_path("/World/Reference").unwrap();
    workspace
        .apply_structural_command(&StructuralCommand::AddReference {
            prim: reference,
            asset_path: dir.path().join("base.usda").to_string_lossy().into_owned(),
            target_path: Some("/World".into()),
        })
        .unwrap();
    workspace.project_topology().unwrap();
    assert!(workspace.prim_at_path("/World/Reference/Box").is_some());

    // Property writes, namespace moves and layer-stack changes still cannot
    // modify the shared domain. Only the overloaded non-path slot is exempt.
    let shared = workspace.prim_at_path("/World/Shared").unwrap();
    assert!(workspace.set_player_role(shared, "local").is_err());
    assert!(
        workspace
            .apply_structural_command(&StructuralCommand::Reparent {
                prim: player,
                new_parent: shared,
            })
            .is_err()
    );
    assert!(
        workspace
            .apply_structural_command(&StructuralCommand::AddSublayer {
                asset_path: sublayer,
            })
            .is_err()
    );
}
