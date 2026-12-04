//! Local half of the target-aware edit facade, available without networking.
use crate::StudioSession;
use idtx_behavior::{
    abi::ErrorCode,
    multiplayer::{MultiplayerOp, MultiplayerRequest},
};
use idtx_scene::PrimNode;
use serde_json::json;

#[derive(Default, bevy_ecs::prelude::Resource)]
struct Pending(Vec<(u64, String, bool)>);

pub(crate) fn submit(
    session: &mut StudioSession,
    request: MultiplayerRequest,
) -> Result<(), String> {
    if !request.capabilities.stage_edit {
        return Err("local scene edits require stage_edit".into());
    }
    let (bits, spawn) = match &request.op {
        MultiplayerOp::SceneSpawn { parent, .. } => (*parent, true),
        MultiplayerOp::SceneTransform { target, .. }
        | MultiplayerOp::SceneActive { target, .. } => (*target, false),
        _ => return Err("not a local scene edit".into()),
    };
    let entity = bevy_ecs::entity::Entity::from_bits(bits);
    let path = session
        .hydrator
        .world()
        .get::<PrimNode>(entity)
        .map(|node| node.path.clone())
        .ok_or("stale or missing scene target")?;
    let protected = session
        .hydrator
        .world()
        .get_resource::<idtx_behavior::domains::ProtectedDomains>();
    if !spawn && protected.is_some_and(|domains| domains.blocks_mutation(&path)) {
        return Err("target is a protected collaboration domain".into());
    }
    let path = match request.op {
        MultiplayerOp::SceneSpawn {
            type_name,
            transform,
            ..
        } => {
            if !matches!(
                type_name.as_str(),
                "Xform" | "Cube" | "Sphere" | "Capsule" | "Cylinder" | "Cone" | "Plane"
            ) {
                return Err("unsupported primitive type".into());
            }
            let child = format!("{}/Spawn_{}", path.trim_end_matches('/'), request.ticket);
            if protected.is_some_and(|domains| domains.blocks_mutation(&child)) {
                return Err("cannot create inside a protected domain".into());
            }
            session
                .service
                .define_session_prim(&child, &type_name)
                .map_err(|e| e.to_string())?;
            if let Err(e) = session
                .service
                .author_session_transform(&child, transform.map(f64::from))
            {
                let _ = session.service.erase_session_prim(&child);
                return Err(e.to_string());
            }
            child
        }
        MultiplayerOp::SceneTransform { transform, .. } => {
            session
                .service
                .author_session_transform(&path, transform.map(f64::from))
                .map_err(|e| e.to_string())?;
            path
        }
        MultiplayerOp::SceneActive { active, .. } => {
            session
                .service
                .set_session_active(&path, active)
                .map_err(|e| e.to_string())?;
            path
        }
        _ => return Err("unsupported scene edit".into()),
    };
    session.hydrator.world_mut().init_resource::<Pending>();
    session
        .hydrator
        .world_mut()
        .resource_mut::<Pending>()
        .0
        .push((request.ticket, path, spawn));
    Ok(())
}

/// Called only after a successful normal projection pass. The same completion
/// guarantee applies to a single-player runtime and an embedded workspace.
pub(crate) fn complete(session: &mut StudioSession, failure: Option<&str>) {
    #[cfg(feature = "physics")]
    if failure.is_none() { session.reconcile_physics(); }
    let pending = session
        .hydrator
        .world_mut()
        .remove_resource::<Pending>()
        .unwrap_or_default();
    for (ticket, path, spawn) in pending.0 {
        let entity = session.hydrator.entity_for_path(&path);
        let collider_failure = entity.and_then(|e| session.hydrator.world().get::<idtx_behavior::ecs::ColliderReadiness>(e))
            .filter(|s| s.0.state == 3).map(|s| s.0.error);
        let (code, value) = if let Some(reason) = failure {
            (
                ErrorCode::InvalidArgument,
                json!({"message":reason,"path":path}),
            )
        } else if let Some(error) = collider_failure {
            (ErrorCode::Unsupported, json!({"message":"collider transform is unsupported","collider_error":error,"path":path}))
        } else if spawn && entity.is_none() {
            (
                ErrorCode::NotFound,
                json!({"message":"created prim is no longer usable","path":path}),
            )
        } else {
            (
                ErrorCode::Ok,
                json!({"state":if spawn {"ready"} else {"applied"},"path":path,"entity":entity.map(|entity| entity.to_bits())}),
            )
        };
        session.behaviors.finish_multiplayer(
            ticket,
            code,
            &serde_json::to_vec(&value).unwrap_or_default(),
        );
    }
}
