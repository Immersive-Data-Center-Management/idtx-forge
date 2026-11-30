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
