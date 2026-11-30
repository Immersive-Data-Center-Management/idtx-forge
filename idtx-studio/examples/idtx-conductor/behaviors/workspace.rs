//! Steps 5-7: enter the remote workspace, publish desktop presence, leave.
//!
//! The destination level owns joining. Travel only carried a session identity;
//! there was no socket, membership, token or USD payload to lose with the lobby.
//! The authored Shared holder starts empty. The join ticket completes after the
//! host applies Core's initial snapshot and projects the composed content.
use idtx_behavior_sdk::prelude::*;
use idtx_behavior_sdk::multiplayer::Ticket;
use idtx_behavior_sdk::arrayvec::ArrayVec;
use idtx_behavior_sdk::scene_edit::ReadyPrim;
use core::fmt::Write;

#[allow(dead_code)]
mod support;
use support::*;

#[derive(Clone, Copy)]
enum Task { Join, Presence, Roster, Spawn, Move, Avatars(bool), Leave }

#[derive(Default)]
pub struct Workspace {
    pending: Option<(Ticket, Task)>,
    signed_out: bool,
    active: bool,
    roster_time: f32,
    last_cube: Option<Entity>,
    cube_number: u32,
    avatars_enabled: bool,
}

#[derive(Deserialize)]
#[serde(crate = "idtx_behavior_sdk::serde")]
struct Joined {
    state: ContextString<16>,
    session_id: ContextString<256>,
    mode: ContextString<32>,
}

#[derive(Deserialize)]
#[serde(crate = "idtx_behavior_sdk::serde")]
struct Roster {
    connected: bool,
    participants: ArrayVec<idtx_behavior_sdk::serde::de::IgnoredAny, 128>,
    message: Option<ContextString<1024>>,
}

#[behavior(kind = "runtime")]
impl Workspace {
    fn on_start(&mut self, ctx: &Ctx) -> Result<()> {
        #[cfg(target_arch = "wasm32")]
        for name in ["PlaceCube", "MoveCube", "Avatars", "Reconnect", "Leave", "Logout"] { ctx.widget().on_click(name, Self::clicked)?; }
        self.avatars_enabled = true;

        let mut buffer = [0u8; 256];
        let Some(length) = ctx.level().read_state(SESSION_STATE, &mut buffer)? else {
            return ctx.stage_edit().set_widget_value("Status", "No selected session. Return to the lobby first.");
        };
        let session_id = core::str::from_utf8(&buffer[..length]).map_err(|_| BehaviorError(ErrorCode::InvalidArgument))?;
        if session_id.is_empty() {
            return ctx.stage_edit().set_widget_value("Status", "No selected session. Return to the lobby first.");
        }
        // Cook/preview re-root a level beneath /World/level. Bare-stage authoring
        // leaves its authored /World root intact. Neither path names remote data.
        let ticket = ctx.multiplayer().join(CORE, session_id, mount_path())?;
        self.pending = Some((ticket, Task::Join));
        ctx.stage_edit().set_widget_value("Session", session_id)?;
        ctx.stage_edit().set_widget_value("Status", "Joining Core and waiting for the authoritative stage...")
    }

    fn on_update(&mut self, ctx: &Ctx, dt: f32) -> Result<()> {
        // Presence transport and avatar updates are native. A slow UI status
        // poll is enough here; no behavior publishes a pose every frame.
        if self.pending.is_none() && self.active {
            self.roster_time += dt.clamp(0.0, 0.1);
            if self.roster_time >= 0.75 {
                self.roster_time = 0.0;
                self.pending = Some((ctx.multiplayer().participants()?, Task::Roster));
            }
        }
        let Some((ticket, task)) = self.pending else { return Ok(()); };
        let mut buffer = [0u8; 16 * 1024];
        let Some(response) = ctx.multiplayer().poll(ticket, &mut buffer)? else { return Ok(()); };
        self.pending = None;
        if !response.is_success() {
            if matches!(task, Task::Join | Task::Presence | Task::Roster) { self.active = false; }
            return ctx.stage_edit().set_widget_value("Status", failure_message(&response).as_str());
        }
        match task {
            Task::Join => {
                let joined: Joined = response.decode()?;
                if joined.state.as_str() != "ready" || joined.mode.as_str() != "collaborative_runtime" {
                    return ctx.stage_edit().set_widget_value("Status", "The joined session did not become runtime-ready.");
                }
                ctx.stage_edit().set_widget_value("Session", joined.session_id.as_str())?;
                // A reconnect replaces the domain, so its presentation starts
                // with the host's default enabled state and fresh handles.
                self.avatars_enabled = true;
                ctx.stage_edit().set_widget_value("AvatarState", "Peer visuals: ON")?;
                // This example uses the built-in desktop player. Core's current
                // presence wire exposes a head pose; bind its local camera, which
                // includes player translation, yaw and desktop look pitch.
                // No player prim is authored into the remote stage.
                let camera = Entity::find("/World/Player/Head/Camera")?;
                let ticket = ctx.multiplayer().activate_presence(camera)?;
                self.pending = Some((ticket, Task::Presence));
                ctx.stage_edit().set_widget_value("Status", "Stage ready. Activating desktop participant presence...")?;
            }
            Task::Presence => {
                self.active = true;
                ctx.stage_edit().set_widget_value("Status", "Connected. WASD moves; mouse looks. Leave keeps the Core session.")?;
            }
            Task::Spawn => {
                // The target-aware facade completes after Core acceptance AND
                // local projection. Only now is a follow-up edit safe. Keeping
                // this host-minted handle cannot authorize another domain.
                let ready: ReadyPrim = response.decode()?;
                self.last_cube = Some(ready.handle());
                self.cube_number = self.cube_number.wrapping_add(1);
                ctx.stage_edit().set_widget_value("Status", "Shared cube ready. Both clients can see it to the right of the menu.")?;
            }
            Task::Move => {
                ctx.stage_edit().set_widget_value("Status", "Core accepted the cube transform and the local replica applied it.")?;
            }
            Task::Avatars(enabled) => {
                self.avatars_enabled = enabled;
                ctx.stage_edit().set_widget_value("AvatarState", if enabled { "Peer visuals: ON" } else { "Peer visuals: OFF" })?;
                ctx.stage_edit().set_widget_value("Status", "Peer presentation changed. Your own presence is still published.")?;
            }
            Task::Roster => {
                let roster: Roster = response.decode()?;
                let mut summary = ContextString::<96>::new();
                let _ = write!(summary, "Remote participants: {}", roster.participants.len());
                ctx.stage_edit().set_widget_value("Peers", summary.as_str())?;
                if let Some(message) = roster.message {
                    ctx.stage_edit().set_widget_value("Status", message.as_str())?;
                } else if !roster.connected {
                    self.active = false;
                    ctx.stage_edit().set_widget_value("Status", "Connection lost. Leave and rejoin from the local lobby.")?;
                }
            }
            Task::Leave => {
                ctx.level().set_state(SESSION_STATE, &[])?;
                if self.signed_out {
                    // Leave while still authenticated, then revoke credentials.
                    auth::clear()?;
                    ctx.level().set_state(SIGNED_IN_STATE, &[0])?;
                    ctx.level().goto("login")?;
                } else { ctx.level().goto("lobby")?; }
            }
        }
        Ok(())
    }

    fn clicked(&mut self, ctx: &Ctx, click: &WidgetClick) -> Result<()> {
        let name = click.element();
        match name.as_str() {
            "PlaceCube" | "MoveCube" if self.active && self.pending.is_none() => {
                let ticket = if name.as_str() == "PlaceCube" {
                    let parent = Entity::find(mount_path())?;
                    let transform = Transform {
                        translation: Vec3::new(2.0 + (self.cube_number % 3) as f32, 0.5, -4.0 - (self.cube_number / 3) as f32),
                        scale: Vec3::splat(0.4),
                        ..Default::default()
                    };
                    // Same facade for local and shared destinations. This parent
                    // is the protected remote mount, so the host must use Core;
                    // an unready/disconnected target can never create locally.
                    self.pending = Some((ctx.scene_edit().spawn_primitive(parent, "Cube", &transform)?, Task::Spawn));
                    return ctx.stage_edit().set_widget_value("Status", "Requesting a shared cube from Core...");
                } else {
                    let Some(cube) = self.last_cube else {
                        return ctx.stage_edit().set_widget_value("Status", "Place a shared cube first, then move its ready handle.");
                    };
                    let parent_world = cube.parent()?.world_matrix()?;
                    let mut transform = Transform::from_matrix(parent_world.inverse() * cube.world_matrix()?);
                    transform.translation.y += 0.25;
                    ctx.scene_edit().set_transform(cube, &transform)?
                };
                self.pending = Some((ticket, Task::Move));
                return ctx.stage_edit().set_widget_value("Status", "Requesting a shared cube transform from Core...");
            }
            "PlaceCube" | "MoveCube" => return Ok(()),
            "Avatars" => {
                if !self.active || self.pending.is_some() { return Ok(()); }
                let enabled = !self.avatars_enabled;
                self.pending = Some((ctx.multiplayer().avatars(enabled)?, Task::Avatars(enabled)));
                return Ok(());
            }
            "Reconnect" => {
                if self.pending.is_some() { return Ok(()); }
                self.active = false;
                self.last_cube = None;
                self.pending = Some((ctx.multiplayer().reconnect()?, Task::Join));
                return ctx.stage_edit().set_widget_value("Status", "Preparing a fresh authoritative replica; no unknown edits are replayed.");
            }
            _ => {}
        }
        if matches!(self.pending, Some((_, Task::Leave))) { return Ok(()); }
        self.signed_out = name.as_str() == "Logout";
        self.active = false;
        // Leave also cancels a join that has not completed yet. Dropping this
        // owner's older ticket is safe because successful leave immediately
        // travels away and destroys all remaining per-behavior reservations.
        // Leave tears down local presence and the transient payload. It never
        // deletes the session, removes another member, or publishes the stage.
        let ticket = ctx.multiplayer().leave()?;
        self.pending = Some((ticket, Task::Leave));
        ctx.stage_edit().set_widget_value("Status", "Leaving this membership and unloading its local replica...")
    }
}

fn mount_path() -> &'static str {
    if Entity::find("/World/level/Shared").is_ok() { "/World/level/Shared" } else { "/World/Shared" }
}
