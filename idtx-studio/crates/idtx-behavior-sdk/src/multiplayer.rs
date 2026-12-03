//! Behavior-driven Core discovery and embedded session lifecycle.
//!
//! All requests are deferred: the host owns HTTP, credentials, sockets and USD.
//! A successful admission returns a ticket, not a ready session. Poll once per
//! frame until completion; joining succeeds only once the host has composed and
//! projected the authoritative snapshot. Results contain no credentials.
//! Native builds return `Unsupported`, so tests cannot mistake a missing host
//! for a successful multiplayer operation.

#[cfg(target_arch = "wasm32")]
use crate::result::check;
use crate::{abi::ErrorCode, result::Result};

/// Core mode is explicit on creation and remains authoritative after joining.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionMode {
    CollaborativeEdit,
    CollaborativeRuntime,
}

/// Content lifetime is independent of mode or publishing the source stage.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Persistence {
    Persistent,
    Ephemeral,
}

/// Host-minted correlation ticket. It is valid only in its originating behavior.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Ticket(pub(crate) u64);

/// One terminal response, borrowing caller-owned scratch memory.
#[derive(Debug)]
pub struct Response<'a> {
    /// `Ok` for success; a failure body describes the reason as JSON.
    pub error: ErrorCode,
    pub body: &'a [u8],
}

impl<'a> Response<'a> {
    #[must_use]
    pub fn is_success(&self) -> bool {
        self.error == ErrorCode::Ok
    }

    /// Decode a result into an allocation-free authored contract. Unknown JSON
    /// properties are ignored by serde unless the contract opts out.
    pub fn decode<T: serde::Deserialize<'a>>(&self) -> Result<T> {
        let mut unescaped = [0u8; crate::abi::MAX_MULTIPLAYER_REQUEST_BYTES];
        let (value, used) = serde_json_core::from_slice_escaped(self.body, &mut unescaped)
            .map_err(|_| crate::result::BehaviorError(ErrorCode::TypeMismatch))?;
        if self.body[used..].iter().any(|b| !b.is_ascii_whitespace()) {
            return Err(ErrorCode::TypeMismatch.into());
        }
        Ok(value)
    }
}

#[derive(serde::Serialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
pub(crate) enum Request<'a> {
    ListStages {
        server: &'a str,
        page: u32,
        page_size: u32,
    },
    CreateStage {
        server: &'a str,
        name: &'a str,
    },
    ListSessions {
        server: &'a str,
        page: u32,
        page_size: u32,
        mode: SessionMode,
    },
    CreateSession {
        server: &'a str,
        stage_id: &'a str,
        mode: SessionMode,
        persistence: Persistence,
    },
    Session {
        server: &'a str,
        session_id: &'a str,
        mode: SessionMode,
    },
    Join {
        server: &'a str,
        session_id: &'a str,
        mount_path: &'a str,
        mode: SessionMode,
    },
    Leave,
    ActivatePresence {
        player: u64,
    },
    DeactivatePresence,
    Participants,
    Reconnect,
    Avatars {
        enabled: bool,
    },
    SceneSpawn {
        parent: u64,
        type_name: &'a str,
        transform: [f32; 16],
    },
    SceneTransform {
        target: u64,
        transform: [f32; 16],
    },
    ScenePayload {
        parent: u64,
        asset: &'a str,
        transform: [f32; 16],
    },
    SceneApplyApi {
        target: u64,
        schema: &'a str,
    },
    SceneActive {
        target: u64,
        active: bool,
    },
}

/// Explicit lifecycle surface obtained from [`crate::ctx::Ctx::multiplayer`].
#[derive(Clone, Copy, Debug)]
pub struct Multiplayer {
    _private: (),
}

impl Multiplayer {
    pub(crate) fn current() -> Self {
        Self { _private: () }
    }

    /// Browse authorized, embedded-compatible stages. Pages are zero-based and
    /// bounded to at most 64 entries; Core eligibility remains authoritative.
    pub fn list_stages(&self, server: &str, page: u32, page_size: u32) -> Result<Ticket> {
        if page_size == 0 || page_size > 64 {
            return Err(ErrorCode::InvalidArgument.into());
        }
        Self::post(&Request::ListStages {
            server,
            page,
            page_size,
        })
    }

    /// Create a simple empty stage with a self-contained collaboration root.
    /// This creates no session and joins nothing.
    pub fn create_stage(&self, server: &str, name: &str) -> Result<Ticket> {
        Self::post(&Request::CreateStage { server, name })
    }

    /// Browse authorized compatible collaborative sessions.
    pub fn list_sessions(&self, server: &str, page: u32, page_size: u32) -> Result<Ticket> {
        self.list_sessions_mode(server, page, page_size, SessionMode::CollaborativeRuntime)
    }

    /// Browse sessions of the exact requested mode. The convenience method
    /// [`list_sessions`](Self::list_sessions) selects runtime multiplayer.
    pub fn list_sessions_mode(
        &self,
        server: &str,
        page: u32,
        page_size: u32,
        mode: SessionMode,
    ) -> Result<Ticket> {
        if page_size == 0 || page_size > 64 {
            return Err(ErrorCode::InvalidArgument.into());
        }
        Self::post(&Request::ListSessions {
            server,
            page,
            page_size,
            mode,
        })
    }

    /// Create an isolated session. Mode and persistence are separate choices.
    pub fn create_session(
        &self,
        server: &str,
        stage_id: &str,
        mode: SessionMode,
        persistence: Persistence,
    ) -> Result<Ticket> {
        Self::post(&Request::CreateSession {
            server,
            stage_id,
            mode,
            persistence,
        })
    }

    /// Fetch/validate the exact selected session before a level transition.
    /// Carry only `server` + `session_id`; join in the destination workspace.
    pub fn session(&self, server: &str, session_id: &str) -> Result<Ticket> {
        self.session_mode(server, session_id, SessionMode::CollaborativeRuntime)
    }

    /// Verify the selected session matches the intended mode, without conversion.
    pub fn session_mode(
        &self,
        server: &str,
        session_id: &str,
        mode: SessionMode,
    ) -> Result<Ticket> {
        Self::post(&Request::Session {
            server,
            session_id,
            mode,
        })
    }

    /// Join and mount at an authored empty holder. Completion means its initial
    /// authoritative content is usable. An unready mount never becomes local.
    pub fn join(&self, server: &str, session_id: &str, mount_path: &str) -> Result<Ticket> {
        self.join_mode(
            server,
            session_id,
            mount_path,
            SessionMode::CollaborativeRuntime,
        )
    }

    /// Edit-mode collaboration uses the same mount contract without presence.
    pub fn join_mode(
        &self,
        server: &str,
        session_id: &str,
        mount_path: &str,
        mode: SessionMode,
    ) -> Result<Ticket> {
        Self::post(&Request::Join {
            server,
            session_id,
            mount_path,
            mode,
        })
    }

    /// Detach the local membership/mount, without deleting or publishing Core
    /// content and without affecting other users.
    pub fn leave(&self) -> Result<Ticket> {
        Self::post(&Request::Leave)
    }

    /// Bind a local desktop/XR player pose to the active runtime membership.
    /// Edit sessions reject this operation. Lobby movement publishes nothing.
    pub fn activate_presence(&self, player: crate::entity::Entity) -> Result<Ticket> {
        Self::post(&Request::ActivatePresence {
            player: player.wire().to_bits(),
        })
    }

    pub fn deactivate_presence(&self) -> Result<Ticket> {
        Self::post(&Request::DeactivatePresence)
    }

    /// Obtain the latest bounded host participant snapshot.
    pub fn participants(&self) -> Result<Ticket> {
        Self::post(&Request::Participants)
    }

    /// Explicit recovery of the selected membership; never replays indeterminate
    /// edits. Completion follows a fresh authoritative snapshot.
    pub fn reconnect(&self) -> Result<Ticket> {
        Self::post(&Request::Reconnect)
    }

    /// Enable/disable trusted local peer visuals independently of publishing.
    pub fn avatars(&self, enabled: bool) -> Result<Ticket> {
        Self::post(&Request::Avatars { enabled })
    }

    /// `None` means still pending. A terminal response is consumed exactly once
    /// after it fits in `scratch`; an undersized buffer fails without consuming
    /// it. At most 16 outstanding/unconsumed tickets are admitted per behavior.
    pub fn poll<'a>(&self, ticket: Ticket, scratch: &'a mut [u8]) -> Result<Option<Response<'a>>> {
        #[cfg(target_arch = "wasm32")]
        {
            let mut metadata = crate::abi::MultiplayerResult::default();
            let capacity = u32::try_from(scratch.len())
                .map_err(|_| crate::result::BehaviorError(ErrorCode::InvalidArgument))?;
            check(ErrorCode::from_u32(unsafe {
                crate::__rt::idtx_multiplayer_poll(
                    ticket.0,
                    scratch.as_mut_ptr(),
                    capacity,
                    (&mut metadata as *mut crate::abi::MultiplayerResult).cast(),
                )
            }))?;
            if metadata.state == 0 {
                return Ok(None);
            }
            if metadata.state > 2 || metadata.body_len as usize > scratch.len() {
                return Err(ErrorCode::InvalidArgument.into());
            }
            Ok(Some(Response {
                error: ErrorCode::from_u32(metadata.error),
                body: &scratch[..metadata.body_len as usize],
            }))
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let _ = (ticket, scratch);
            Err(ErrorCode::Unsupported.into())
        }
    }

    fn post(request: &Request<'_>) -> Result<Ticket> {
        let mut json = [0u8; crate::abi::MAX_MULTIPLAYER_REQUEST_BYTES];
        let length = serde_json_core::to_slice(request, &mut json)
            .map_err(|_| crate::result::BehaviorError(ErrorCode::InvalidArgument))?;
        #[cfg(target_arch = "wasm32")]
        {
            let mut ticket = 0;
            check(ErrorCode::from_u32(unsafe {
                crate::__rt::idtx_multiplayer_request(json.as_ptr(), length as u32, &mut ticket)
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

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn response_decodes_escaped_catalog_names() {
        #[derive(serde::Deserialize)]
        struct Stage {
            name: crate::context::ContextString<64>,
        }
        let response = Response {
            error: ErrorCode::Ok,
            body: br#"{"name":"The \"blue\" room"}"#,
        };
        assert_eq!(
            response.decode::<Stage>().unwrap().name.as_str(),
            "The \"blue\" room"
        );
    }
    #[test]
    fn native_cannot_report_network_success() {
        let api = Multiplayer::current();
        assert_eq!(
            api.create_stage("http://localhost:8080", "room")
                .unwrap_err()
                .0,
            ErrorCode::Unsupported
        );
        assert_eq!(api.leave().unwrap_err().0, ErrorCode::Unsupported);
        assert_eq!(
            api.list_stages("http://localhost:8080", 0, 65)
                .unwrap_err()
                .0,
            ErrorCode::InvalidArgument
        );
    }

    #[test]
    fn wire_request_keeps_mode_and_persistence_explicit() {
        let mut json = [0; 512];
        let length = serde_json_core::to_slice(
            &Request::CreateSession {
                server: "http://localhost:8080",
                stage_id: "stage",
                mode: SessionMode::CollaborativeRuntime,
                persistence: Persistence::Persistent,
            },
            &mut json,
        )
        .unwrap();
        let text = core::str::from_utf8(&json[..length]).unwrap();
        assert!(text.contains("\"mode\":\"collaborative_runtime\""));
        assert!(text.contains("\"persistence\":\"persistent\""));
    }
}
