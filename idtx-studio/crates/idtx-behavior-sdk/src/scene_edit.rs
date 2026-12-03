//! Target-aware local/shared scene edits.
//!
//! The caller supplies an existing entity handle. Only the native host resolves
//! its domain, permissions and namespace. A mount that is loading/disconnected
//! fails explicitly; it never falls back to local authoring. Shared success
//! follows Core acceptance, replica application and usable local projection.
//! Local creation likewise completes after projection. Subsequent edits have
//! their own tickets; admission is never authoritative completion.
use crate::{
    abi::ErrorCode,
    entity::{Entity, Transform},
    multiplayer::{Multiplayer, Request, Response, Ticket},
    result::Result,
};

/// Result contract for successful primitive creation. `path` is the canonical
/// composed workspace path; `entity` is a locally usable handle, not a server id.
#[derive(Debug, serde::Deserialize)]
pub struct ReadyPrim {
    pub path: crate::context::ContextString<2048>,
    pub entity: u64,
}

impl ReadyPrim {
    #[must_use]
    pub fn handle(&self) -> Entity {
        Entity::from_wire(crate::abi::Entity::from_bits(self.entity))
    }
}

/// Obtain through [`crate::ctx::Ctx::scene_edit`]. Local destinations require
/// `stage_edit`; shared destinations require `multiplayer` and Core edit rights.
#[derive(Clone, Copy, Debug)]
pub struct SceneEdit {
    _private: (),
}

impl SceneEdit {
    pub(crate) fn current() -> Self {
        Self { _private: () }
    }

    /// Create a supported primitive beneath a live local/shared parent. Initial
    /// transform is parent-relative in workspace units. The host owns naming.
    pub fn spawn_primitive(
        &self,
        parent: Entity,
        type_name: &str,
        initial: &Transform,
    ) -> Result<Ticket> {
        Self::post(&Request::SceneSpawn {
            parent: parent.wire().to_bits(),
            type_name,
            transform: matrix(initial)?,
        })
    }

    /// Set a parent-relative local transform through the target's authority.
    pub fn set_transform(&self, target: Entity, transform: &Transform) -> Result<Ticket> {
        Self::post(&Request::SceneTransform {
            target: target.wire().to_bits(),
            transform: matrix(transform)?,
        })
    }

    /// Create a server-resolved payload beneath a ready shared parent. Asset is
    /// the catalogue's payload/reference path, not a local prototype ID. Ready
    /// follows the authoritative echo, asset preparation, composition and projection.
    pub fn spawn_payload(&self, parent: Entity, asset: &str, initial: &Transform) -> Result<Ticket> {
        if asset.is_empty() || asset.len() > 4096 || asset.chars().any(char::is_control) {
            return Err(ErrorCode::InvalidArgument.into());
        }
        Self::post(&Request::ScenePayload { parent: parent.wire().to_bits(), asset, transform: matrix(initial)? })
    }

    /// Append a single-apply API schema through the target's authority. Existing
    /// schema opinions are preserved. Shared completion includes Core's schema
    /// acknowledgement and the rehydrated local projection.
    pub fn apply_api(&self, target: Entity, schema: &str) -> Result<Ticket> {
        if schema.is_empty() || schema.len() > 256 || !schema.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            return Err(ErrorCode::InvalidArgument.into());
        }
        Self::post(&Request::SceneApplyApi { target: target.wire().to_bits(), schema })
    }

    /// Soft-delete/restore supported roots. Shared content is never removed by
    /// requester teardown; Core validates which roots permit active-state edits.
    pub fn set_active(&self, target: Entity, active: bool) -> Result<Ticket> {
        Self::post(&Request::SceneActive {
            target: target.wire().to_bits(),
            active,
        })
    }

    /// Poll once per frame using caller-owned scratch. A returned response is
    /// consumed; inspect `is_success()` before decoding a [`ReadyPrim`].
    pub fn poll<'a>(&self, ticket: Ticket, scratch: &'a mut [u8]) -> Result<Option<Response<'a>>> {
        Multiplayer::current().poll(ticket, scratch)
    }

    fn post(request: &Request<'_>) -> Result<Ticket> {
        let mut json = [0u8; crate::abi::MAX_MULTIPLAYER_REQUEST_BYTES];
        let length = serde_json_core::to_slice(request, &mut json)
            .map_err(|_| crate::result::BehaviorError(ErrorCode::InvalidArgument))?;
        #[cfg(target_arch = "wasm32")]
        {
            let mut ticket = 0;
            crate::result::check(ErrorCode::from_u32(unsafe {
                crate::__rt::idtx_scene_edit_request(json.as_ptr(), length as u32, &mut ticket)
            }))?;
            Ok(Ticket(ticket))
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let _ = length;
            Err(ErrorCode::Unsupported.into())
        }
    }
}

fn matrix(transform: &Transform) -> Result<[f32; 16]> {
    if !transform.translation.is_finite()
        || !transform.rotation.is_finite()
        || !transform.scale.is_finite()
        || !transform.rotation.is_normalized()
    {
        return Err(ErrorCode::InvalidArgument.into());
    }
    let value = transform.to_matrix().to_cols_array();
    if !value.iter().all(|v| v.is_finite()) {
        return Err(ErrorCode::InvalidArgument.into());
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn target_aware_native_operations_fail_explicitly() {
        let scene = SceneEdit::current();
        let parent = Entity::from_wire(crate::abi::Entity::from_bits(5));
        assert_eq!(
            scene
                .spawn_primitive(parent, "Cube", &Transform::default())
                .unwrap_err()
                .0,
            ErrorCode::Unsupported
        );
        assert_eq!(
            scene.set_active(parent, false).unwrap_err().0,
            ErrorCode::Unsupported
        );
        assert_eq!(
            scene
                .set_transform(
                    parent,
                    &Transform {
                        translation: glam::Vec3::NAN,
                        ..Default::default()
                    }
                )
                .unwrap_err()
                .0,
            ErrorCode::InvalidArgument
        );
    }
}
