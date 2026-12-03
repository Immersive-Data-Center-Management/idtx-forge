//! Host-owned authority boundary for payload-backed shared content.
//!
//! Authored USD cannot grant local authority by changing a role or capability
//! token. The session installs these paths before composing a remote payload.
use bevy_ecs::prelude::Resource;

#[derive(Debug, Clone, Default, Resource)]
pub struct ProtectedDomains {
    mounts: Vec<String>,
}

fn at_or_below(path: &str, root: &str) -> bool {
    path == root
        || (root == "/" && path.starts_with('/'))
        || path
            .strip_prefix(root)
            .is_some_and(|suffix| suffix.starts_with('/'))
}

impl ProtectedDomains {
    /// Register an absolute mount holder. The initial supported profile has one
    /// mount, while the authority check is domain-count independent.
    pub fn protect(&mut self, mount: &str) -> Result<(), idtx_behavior_abi::ErrorCode> {
        if !mount.starts_with('/')
            || mount == "/"
            || mount.ends_with('/')
            || mount
                .split('/')
                .skip(1)
                .any(|part| part.is_empty() || part == "." || part == ".." || part.contains('.'))
        {
            return Err(idtx_behavior_abi::ErrorCode::InvalidArgument);
        }
        if !self.mounts.iter().any(|p| p == mount) {
            self.mounts.push(mount.to_owned());
        }
        Ok(())
    }

    pub fn unprotect(&mut self, mount: &str) {
        self.mounts.retain(|p| p != mount);
    }

    /// Membership/provenance: remote content and the mount boundary itself.
    #[must_use]
    pub fn contains(&self, path: &str) -> bool {
        self.mounts.iter().any(|mount| at_or_below(path, mount))
    }

    /// Strict content only, excluding the host-owned mount boundary.
    #[must_use]
    pub fn contains_content(&self, path: &str) -> bool {
        self.mounts.iter().any(|mount| path != mount && at_or_below(path, mount))
    }

    /// A local mutation cannot modify the boundary/subtree or any ancestor
    /// capable of moving, replacing or hiding that boundary.
    #[must_use]
    pub fn blocks_mutation(&self, path: &str) -> bool {
        self.mounts
            .iter()
            .any(|mount| at_or_below(path, mount) || at_or_below(mount, path))
    }

    /// Creation checks the actual child destination, allowing local siblings
    /// beside the mount without allowing replacement of the mount.
    #[must_use]
    pub fn blocks_child(&self, parent: &str, child: &str) -> bool {
        if child.starts_with('/') || child.split('/').any(|part| part == "." || part == "..") {
            return true;
        }
        self.blocks_mutation(&format!("{}/{child}", parent.trim_end_matches('/')))
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.mounts.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Capabilities, SessionEditOp, ecs,
        stage_access::{HostState, WorldScope, to_wire},
    };
    use idtx_behavior_abi::{ErrorCode, PlaybackCommandKind, Xform};

    #[test]
    fn legacy_local_mutations_cannot_cross_the_host_domain_boundary() {
        let mut world = bevy_ecs::world::World::new();
        let root = world
            .spawn((ecs::UsdPath("/World".into()), ecs::Transform::default()))
            .id();
        let mount = world
            .spawn((
                ecs::UsdPath("/World/Shared".into()),
                ecs::Transform::default(),
            ))
            .id();
        let remote = world
            .spawn((
                ecs::UsdPath("/World/Shared/Box".into()),
                ecs::Transform::default(),
            ))
            .id();
        let local = world
            .spawn((
                ecs::UsdPath("/World/Local".into()),
                ecs::Transform::default(),
            ))
            .id();
        let mut domains = ProtectedDomains::default();
        domains.protect("/World/Shared").unwrap();
        world.insert_resource(domains);
        let mut state = HostState::new(
            Capabilities::all(),
            to_wire(local),
            wasmtime::StoreLimits::default(),
        );
        let mut scope = WorldScope::new(&mut state, &mut world);
        for entity in [root, mount, remote] {
            assert_eq!(
                scope.state().set_xform(to_wire(entity), &Xform::default()),
                Err(ErrorCode::ReadOnly)
            );
            assert_eq!(
                scope
                    .state()
                    .post_session_edit(to_wire(entity), SessionEditOp::RemovePrim),
                Err(ErrorCode::ReadOnly)
            );
            assert_eq!(
                scope.state().post_physics_control(to_wire(entity), true),
                Err(ErrorCode::ReadOnly)
            );
            assert_eq!(
                scope.state().post_playback(
                    to_wire(entity),
                    "clip".into(),
                    PlaybackCommandKind::Play,
                    0.0
                ),
                Err(ErrorCode::ReadOnly)
            );
        }
        assert!(
            scope
                .state()
                .post_session_edit(
                    to_wire(root),
                    SessionEditOp::DefinePrim {
                        type_name: "Cube".into(),
                        name: "LocalCube".into()
                    }
                )
                .is_ok()
        );
        assert_eq!(
            scope.state().post_session_edit(
                to_wire(root),
                SessionEditOp::DefinePrim {
                    type_name: "Cube".into(),
                    name: "Shared".into()
                }
            ),
            Err(ErrorCode::ReadOnly)
        );
        assert_eq!(
            scope.state().post_session_edit(
                to_wire(root),
                SessionEditOp::SetWidgetImage { name: "Shared/Image".into(), image: "thumbnail.png".into() },
            ),
            Err(ErrorCode::ReadOnly),
            "image assignment must protect the actual child destination",
        );
        assert!(scope.state().post_session_edit(
            to_wire(root),
            SessionEditOp::SetWidgetImage { name: "Local/Image".into(), image: "thumbnail.png".into() },
        ).is_ok());
        assert!(
            scope
                .state()
                .set_xform(to_wire(local), &Xform::default())
                .is_ok()
        );
    }
    #[test]
    fn namespace_and_ancestry_are_segment_aware() {
        let mut domains = ProtectedDomains::default();
        domains.protect("/World/Shared").unwrap();
        for path in ["/", "/World", "/World/Shared", "/World/Shared/Box"] {
            assert!(domains.blocks_mutation(path), "{path}");
        }
        for path in ["/World/SharedOther", "/World/Player", "/Other"] {
            assert!(!domains.blocks_mutation(path), "{path}");
        }
        assert!(domains.blocks_child("/World", "Shared"));
        assert!(!domains.blocks_child("/World", "LocalBox"));
        assert!(!domains.contains("/World"));
        domains.unprotect("/World/Shared");
        assert!(!domains.blocks_mutation("/World"));
    }
}
