//! The actual WASM seam, including isolated Store execution and native-import
//! bounds. Hardware effects are tested separately by the native acceptance run.
use idtx_behavior::*;
use bevy_ecs::world::World;
use std::{collections::BTreeMap, time::{Duration, Instant}};

fn manifest() -> BehaviorManifest {
    BehaviorManifest { name: "media".into(), version: "1".into(), uuid: "media".into(),
        kind: abi::BehaviorKind::Runtime, ship: true, params: BTreeMap::new(), inputs: Vec::new(),
        capabilities: Capabilities::from_tokens(["xform_write"]), memory_mb: None }
}
fn guest(worker: &str) -> Vec<u8> {
    wat::parse_str(format!(r#"(module
        (import "idtx" "idtx_entity_self" (func $self (result i64)))
        (import "idtx" "idtx_set_xform" (func $set (param i64 i32) (result i32)))
        (import "idtx" "idtx_processing_start" (func $start (param i32) (result i32)))
        (import "idtx" "idtx_processing_send" (func $send (param i32) (result i32)))
        (import "idtx" "idtx_processing_receive" (func $receive (param i32) (result i32)))
        (import "idtx" "idtx_processing_state" (func $state (param i32) (result i32)))
        (memory (export "memory") 1)
        (global $worker (mut i32) (i32.const 0))
        (global $frames (mut i32) (i32.const 0))
        (func (export "_idtx_abi_version") (result i32) i32.const 3)
        (func (export "_idtx_on_start") (drop (call $start (i32.const 1))))
        (func (export "_idtx_on_media") {worker})
        (func (export "_idtx_on_update") (param f32)
            (if (global.get $worker) (then unreachable))
            (global.set $frames (i32.add (global.get $frames) (i32.const 1)))
            (f32.store (i32.const 0) (f32.convert_i32_u (global.get $frames)))
            (f32.store (i32.const 24) (f32.const 1))
            (f32.store (i32.const 28) (f32.const 1))
            (f32.store (i32.const 32) (f32.const 1))
            (f32.store (i32.const 36) (f32.const 1))
            (if (i32.eqz (call $receive (i32.const 128)))
                (then (f32.store (i32.const 4) (f32.convert_i32_u (i32.load (i32.const 148))))))
            (drop (call $state (i32.const 256)))
            (f32.store (i32.const 8) (f32.convert_i32_u (i32.load (i32.const 256))))
            (drop (call $set (call $self) (i32.const 0)))))"#)).unwrap()
}

#[test]
fn isolated_worker_progresses_without_frames_and_cannot_mutate_the_live_world() {
    let wasm = guest(r#"
        (global.set $worker (i32.add (global.get $worker) (i32.const 1)))
        (if (i32.ne (call $set (i64.const 0) (i32.const 0)) (i32.const 4)) (then unreachable))
        (i32.store (i32.const 80) (i32.const 77))
        (i32.store (i32.const 84) (global.get $worker))
        (drop (call $send (i32.const 64)))"#);
    let mut host = BehaviorHost::with_defaults();
    host.register_module(&wasm, manifest()).unwrap();
    let mut world = World::new();
    let entity = world.spawn(ecs::Transform::default()).id();
    let wire = entity_to_wire(entity);
    host.attach(&mut world, wire, "media").unwrap();
    host.run_frame(&mut world, 0.01, PlayState::Playing);
    std::thread::sleep(Duration::from_millis(100)); // Rendering deliberately delayed.
    let deadline = Instant::now() + Duration::from_secs(3);
    while world.get::<ecs::Transform>(entity).unwrap().translation.y == 0.0 {
        host.run_frame(&mut world, 0.01, PlayState::Playing);
        assert!(Instant::now() < deadline, "worker did not publish");
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(host.diagnostics(wire, "media").unwrap().2, 0);
    host.dispatch_stage_event(&mut world, StageEvent::PlayStop);
    host.run_frame(&mut world, 0.01, PlayState::Authoring);
    host.dispatch_stage_event(&mut world, StageEvent::PlayStart);
    host.run_frame(&mut world, 0.01, PlayState::Playing);
    host.detach_all(&mut world);
}

#[test]
fn runaway_processing_is_fuel_limited_without_disabling_frame_behavior() {
    let mut host = BehaviorHost::with_defaults();
    host.register_module(&guest("(loop $forever (br $forever))"), manifest()).unwrap();
    let mut world = World::new();
    let entity = world.spawn(ecs::Transform::default()).id();
    let wire = entity_to_wire(entity);
    host.attach(&mut world, wire, "media").unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        host.run_frame(&mut world, 0.01, PlayState::Playing);
        if world.get::<ecs::Transform>(entity).unwrap().translation.z == abi::media::FAILED as f32 { break; }
        assert!(Instant::now() < deadline, "runaway worker was not stopped");
        std::thread::sleep(Duration::from_millis(2));
    }
    let before = world.get::<ecs::Transform>(entity).unwrap().translation.x;
    host.run_frame(&mut world, 0.01, PlayState::Playing);
    assert!(world.get::<ecs::Transform>(entity).unwrap().translation.x > before);
    assert_eq!(host.diagnostics(wire, "media").unwrap().2, 0);
    host.detach_all(&mut world);
}

#[test]
fn buffer_copy_limits_and_bad_output_pointers_are_checked_before_allocation() {
    let wasm = wat::parse_str(r#"(module
        (import "idtx" "idtx_buffer_create" (func $create (param i32 i32) (result i32)))
        (import "idtx" "idtx_buffer_write" (func $write (param i64 i32 i32 i32) (result i32)))
        (memory (export "memory") 1)
        (func (export "_idtx_abi_version") (result i32) i32.const 3)
        (func (export "_idtx_on_attach")
            (if (i32.ne (call $create (i32.const 8) (i32.const 65535)) (i32.const 6)) (then unreachable))
            (if (i32.ne (call $write (i64.const 0) (i32.const 0) (i32.const 0) (i32.const 4097)) (i32.const 14)) (then unreachable))
            (if (call $create (i32.const 8) (i32.const 8)) (then unreachable))))"#).unwrap();
    let mut host = BehaviorHost::with_defaults();
    host.register_module(&wasm, manifest()).unwrap();
    let mut world = World::new();
    let wire = entity_to_wire(world.spawn_empty().id());
    host.attach(&mut world, wire, "media").unwrap();
    assert_eq!(host.diagnostics(wire, "media").unwrap().2, 0);
    host.detach_all(&mut world);
}
