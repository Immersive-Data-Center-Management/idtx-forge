//! Exercise lifecycle admission and result consumption through real WASM memory.
use bevy_ecs::world::World;
use idtx_behavior::{
    BehaviorHost, BehaviorManifest, Capabilities, Limits, PlayState, SpawnStatus, entity_to_wire,
};
use idtx_behavior_abi::{BehaviorKind, ErrorCode};

#[test]
fn scene_edit_import_links_with_either_local_or_shared_grant() {
    let wasm = wat::parse_str(
        r#"(module
      (import "idtx" "idtx_scene_edit_request" (func (param i32 i32 i32) (result i32)))
      (import "idtx" "idtx_multiplayer_poll" (func (param i64 i32 i32 i32) (result i32)))
      (func (export "_idtx_abi_version") (result i32) i32.const 3))"#,
    )
    .unwrap();
    assert!(
        !idtx_behavior::verify_link(&wasm, Capabilities::default())
            .unwrap()
            .links
    );
    for grant in ["stage_edit", "multiplayer"] {
        let report = idtx_behavior::verify_link(&wasm, Capabilities::from_tokens([grant])).unwrap();
        assert!(report.links);
        assert!(report.missing.is_empty());
        assert!(report.unused.is_empty());
    }
    let report = idtx_behavior::verify_link(
        &wasm,
        Capabilities::from_tokens(["stage_edit", "multiplayer"]),
    )
    .unwrap();
    assert!(report.missing.is_empty() && report.unused.is_empty());
}

#[test]
fn lifecycle_imports_require_grant_and_never_consume_failed_output_writes() {
    let json =
        r#"{"operation":"list_stages","server":"http://localhost:8080","page":0,"page_size":4}"#;
    let data: String = json.bytes().map(|byte| format!("\\{byte:02x}")).collect();
    let wasm = wat::parse_str(format!(r#"(module
      (import "idtx" "idtx_multiplayer_request" (func $request (param i32 i32 i32) (result i32)))
      (import "idtx" "idtx_multiplayer_poll" (func $poll (param i64 i32 i32 i32) (result i32)))
      (memory (export "memory") 1)
      (data (i32.const 16) "{data}")
      (func (export "_idtx_abi_version") (result i32) i32.const 3)
      (func $expect (param $a i32) (param $b i32)
        (if (i32.ne (local.get $a) (local.get $b)) (then unreachable)))
      (func (export "_idtx_on_start")
        ;; Admission validates the ticket-output range before enqueuing work.
        (call $expect (call $request (i32.const 16) (i32.const {length}) (i32.const 65532)) (i32.const 6))
        (call $expect (call $request (i32.const 65532) (i32.const {length}) (i32.const 200)) (i32.const 6))
        (call $expect (call $request (i32.const 16) (i32.const 8193) (i32.const 200)) (i32.const 6))
        (call $expect (call $request (i32.const 16) (i32.const {length}) (i32.const 200)) (i32.const 0))
        (call $expect (call $poll (i64.load (i32.const 200)) (i32.const 300) (i32.const 64) (i32.const 220)) (i32.const 0))
        (call $expect (i32.load (i32.const 220)) (i32.const 0)))
      (func (export "_idtx_on_interact")
        ;; Every failed buffer check must leave the completed ticket readable.
        (call $expect (call $poll (i64.load (i32.const 200)) (i32.const 300) (i32.const 64) (i32.const 65532)) (i32.const 6))
        (call $expect (call $poll (i64.load (i32.const 200)) (i32.const 300) (i32.const 1) (i32.const 220)) (i32.const 6))
        (call $expect (call $poll (i64.load (i32.const 200)) (i32.const 220) (i32.const 64) (i32.const 220)) (i32.const 6))
        (call $expect (call $poll (i64.load (i32.const 200)) (i32.const 300) (i32.const 64) (i32.const 220)) (i32.const 0))
        (call $expect (i32.load (i32.const 220)) (i32.const 1))
        (call $expect (call $poll (i64.load (i32.const 200)) (i32.const 300) (i32.const 64) (i32.const 220)) (i32.const 2))))"#, length=json.len())).unwrap();
    assert!(
        !idtx_behavior::verify_link(&wasm, Capabilities::default())
            .unwrap()
            .links
    );
    let caps = Capabilities::from_tokens(["multiplayer"]);
    assert!(idtx_behavior::verify_link(&wasm, caps).unwrap().links);
    let mut host = BehaviorHost::new(Limits::runtime(), Default::default());
    host.register_module(
        &wasm,
        BehaviorManifest {
            name: "multiplayer".into(),
            version: "1".into(),
            uuid: "multiplayer".into(),
            kind: BehaviorKind::Runtime,
            ship: true,
            params: Default::default(),
            inputs: vec![],
            capabilities: caps,
            memory_mb: None,
        },
    )
    .unwrap();
    let mut world = World::new();
    let entity = entity_to_wire(world.spawn_empty().id());
    host.attach(&mut world, entity, "multiplayer").unwrap();
    host.run_frame(&mut world, 0.01, PlayState::Playing);
    assert_eq!(
        host.instance_readiness(entity, "multiplayer", true),
        Some(SpawnStatus::Ready)
    );
    let requests = host.drain_multiplayer_requests();
    assert_eq!(requests.len(), 1);
    let ticket = requests[0].ticket;
    assert!(host.has_pending_multiplayer(ticket));
    assert!(host.finish_multiplayer(ticket, ErrorCode::Ok, br#"{"stages":[]}"#));
    host.interact(&mut world, entity);
    assert_eq!(host.diagnostics(entity, "multiplayer").unwrap().2, 0);
    assert!(!host.finish_multiplayer(ticket, ErrorCode::Ok, b"{}"));
}
