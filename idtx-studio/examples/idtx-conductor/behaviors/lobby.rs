//! Steps 2-4: browse Core, create a stage/session, or join a selected session.
//!
//! Only the host talks to Core. Each button admits one typed request and polls
//! its ticket on later frames. The native host implements the transport protocol,
//! token handling, WebSocket work and USD namespace translation.
//! Creation does not mount anything: after Core returns the exact session, we
//! carry its non-secret ID into the destination level, which owns joining.
use idtx_behavior_sdk::prelude::*;
use idtx_behavior_sdk::arrayvec::ArrayVec;
use idtx_behavior_sdk::multiplayer::{Persistence, SessionMode, Ticket};
use core::fmt::Write;

#[allow(dead_code)]
mod support;
use support::*;

#[derive(Clone, Copy)]
enum Task { Stages, Sessions, NewStage, NewSession, Prepare }

#[derive(Default)]
pub struct Lobby {
    pending: Option<(Ticket, Task)>,
    stages: ArrayVec<Stage, 4>,
    sessions: ArrayVec<Session, 4>,
    stage_page: u32,
    session_page: u32,
    stage_total: u32,
    session_total: u32,
}

#[behavior(kind = "runtime")]
impl Lobby {
    fn on_start(&mut self, ctx: &Ctx) -> Result<()> {
        let mut signed_in = [0u8; 1];
        if ctx.level().read_state(SIGNED_IN_STATE, &mut signed_in)? != Some(1) || signed_in[0] != 1 {
            // This is a navigation hint only. Every Core call still authenticates
            // independently, so editing carried state grants no remote authority.
            return ctx.level().goto("login");
        }
        #[cfg(target_arch = "wasm32")]
        for name in ["CreateStage", "Refresh", "Logout", "StagesPrevious", "StagesNext", "SessionsPrevious", "SessionsNext",
            "Stage0", "Stage1", "Stage2", "Stage3", "Session0", "Session1", "Session2", "Session3"] {
            ctx.widget().on_click(name, Self::clicked)?;
        }
        self.load_stages(ctx)
    }

    fn on_update(&mut self, ctx: &Ctx, _dt: f32) -> Result<()> {
        let Some((ticket, task)) = self.pending else { return Ok(()); };
        let mut buffer = [0u8; 16 * 1024];
        let Some(response) = ctx.multiplayer().poll(ticket, &mut buffer)? else { return Ok(()); };
        self.pending = None;
        if !response.is_success() {
            // Do not automatically repeat creation after an uncertain outcome.
            // Refresh the catalog first: the server may have created the object.
            let status = failure_message(&response);
            return ctx.stage_edit().set_widget_value("Status", status.as_str());
        }
        match task {
            Task::Stages => {
                let page: StagePage = response.decode()?;
                self.stages = page.stages;
                self.stage_total = page.total;
                self.publish(ctx)?;
                self.load_sessions(ctx)?;
            }
            Task::Sessions => {
                let page: SessionPage = response.decode()?;
                self.sessions = page.sessions;
                self.session_total = page.total;
                self.publish(ctx)?;
                ctx.stage_edit().set_widget_value("Status", "Choose a stage to start a session, or join an existing session.")?;
            }
            Task::NewStage => {
                let stage: Stage = response.decode()?;
                if !stage.eligible {
                    return ctx.stage_edit().set_widget_value("Status", "Core created the stage but did not mark it eligible.");
                }
                // Two deliberately separate Core operations. A failed session
                // creation still leaves this newly created stage in the catalog.
                self.create_session(ctx, stage.stage_id.as_str())?;
            }
            Task::NewSession => {
                let session: Session = response.decode()?;
                self.prepare(ctx, &session)?;
            }
            Task::Prepare => {
                let session: Session = response.decode()?;
                if !session.is_runtime() {
                    return ctx.stage_edit().set_widget_value("Status", "Selected session is not collaborative_runtime.");
                }
                // Travel owns its bounded carry. The password, token, membership
                // and live transport are intentionally absent from this state.
                ctx.level().set_state(SESSION_STATE, session.session_id.as_bytes())?;
                ctx.stage_edit().set_widget_value("Status", "Session prepared. Travelling to the shared workspace...")?;
                ctx.level().goto("workspace")?;
            }
        }
        Ok(())
    }

    fn clicked(&mut self, ctx: &Ctx, click: &WidgetClick) -> Result<()> {
        let element = click.element();
        let name = element.as_str();
        if name == "Logout" {
            auth::clear()?;
            ctx.level().set_state(SIGNED_IN_STATE, &[0])?;
            ctx.level().set_state(SESSION_STATE, &[])?;
            return ctx.level().goto("login");
        }
        if self.pending.is_some() {
            return ctx.stage_edit().set_widget_value("Status", "Waiting for Core; please wait before another operation.");
        }
        match name {
            "CreateStage" => {
                let ticket = ctx.multiplayer().create_stage(CORE, "Conductor desktop multiplayer world")?;
                self.pending = Some((ticket, Task::NewStage));
                ctx.stage_edit().set_widget_value("Status", "Creating an empty Core stage...")?;
            }
            "Refresh" => self.load_stages(ctx)?,
            "StagesPrevious" => { self.stage_page = self.stage_page.saturating_sub(1); self.load_stages(ctx)?; }
            "StagesNext" => {
                if (self.stage_page + 1) * PAGE_SIZE < self.stage_total { self.stage_page += 1; }
                self.load_stages(ctx)?;
            }
            "SessionsPrevious" => { self.session_page = self.session_page.saturating_sub(1); self.load_sessions(ctx)?; }
            "SessionsNext" => {
                if (self.session_page + 1) * PAGE_SIZE < self.session_total { self.session_page += 1; }
                self.load_sessions(ctx)?;
            }
            _ => {
                if let Some(index) = row_index(name, "Stage") {
                    if let Some(stage) = self.stages.get(index).cloned() {
                        if stage.eligible { self.create_session(ctx, stage.stage_id.as_str())?; }
                    }
                } else if let Some(index) = row_index(name, "Session") {
                    if let Some(session) = self.sessions.get(index).cloned() { self.prepare(ctx, &session)?; }
                }
            }
        }
        Ok(())
    }

    fn load_stages(&mut self, ctx: &Ctx) -> Result<()> {
        let ticket = ctx.multiplayer().list_stages(CORE, self.stage_page, PAGE_SIZE)?;
        self.pending = Some((ticket, Task::Stages));
        ctx.stage_edit().set_widget_value("Status", "Loading authorized, eligible stages from Core...")
    }

    fn load_sessions(&mut self, ctx: &Ctx) -> Result<()> {
        let ticket = ctx.multiplayer().list_sessions(CORE, self.session_page, PAGE_SIZE)?;
        self.pending = Some((ticket, Task::Sessions));
        ctx.stage_edit().set_widget_value("Status", "Loading compatible runtime sessions from Core...")
    }

    fn create_session(&mut self, ctx: &Ctx, stage: &str) -> Result<()> {
        let ticket = ctx.multiplayer().create_session(CORE, stage, SessionMode::CollaborativeRuntime, Persistence::Persistent)?;
        self.pending = Some((ticket, Task::NewSession));
        ctx.stage_edit().set_widget_value("Status", "Creating a persistent runtime session on Core...")
    }

    fn prepare(&mut self, ctx: &Ctx, session: &Session) -> Result<()> {
        if !session.is_runtime() {
            return ctx.stage_edit().set_widget_value("Status", "This example only joins collaborative_runtime sessions.");
        }
        let ticket = ctx.multiplayer().session(CORE, session.session_id.as_str())?;
        self.pending = Some((ticket, Task::Prepare));
        ctx.stage_edit().set_widget_value("Status", "Checking the exact selected Core session before travel...")
    }

    fn publish(&self, ctx: &Ctx) -> Result<()> {
        for index in 0..4 {
            let mut field = ContextString::<24>::new();
            let _ = write!(field, "StageLabel{index}");
            let mut stage_label = ContextString::<96>::new();
            if let Some(stage) = self.stages.get(index) {
                let _ = write!(stage_label, "{} [{}]", label_prefix(stage.name.as_str(), 26), label_prefix(stage.stage_id.as_str(), 8));
            } else { let _ = stage_label.try_push_str("(no stage)"); }
            ctx.stage_edit().set_widget_value(field.as_str(), stage_label.as_str())?;
            field.clear();
            let _ = write!(field, "SessionLabel{index}");
            let mut label = ContextString::<384>::new();
            if let Some(session) = self.sessions.get(index) {
                let _ = write!(label, "{}... | {} connected", label_prefix(session.session_id.as_str(), 14), session.client_count);
            } else { let _ = label.try_push_str("(no session)"); }
            ctx.stage_edit().set_widget_value(field.as_str(), label.as_str())?;
        }
        let mut summary = ContextString::<128>::new();
        let _ = write!(summary, "Stages: {}  page {}     Sessions: {}  page {}", self.stage_total, self.stage_page + 1, self.session_total, self.session_page + 1);
        ctx.stage_edit().set_widget_value("Pages", summary.as_str())
    }
}

fn row_index(name: &str, prefix: &str) -> Option<usize> {
    let suffix = name.strip_prefix(prefix)?;
    if suffix.len() != 1 { return None; }
    let index = suffix.as_bytes()[0].checked_sub(b'0')?;
    (index < 4).then_some(usize::from(index))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn row_selectors_cannot_address_outside_the_displayed_page() {
        assert_eq!(row_index("Stage3", "Stage"), Some(3));
        for value in ["Stage4", "Stage-1", "Stage00", "StagesNext", "Other0"] {
            assert_eq!(row_index(value, "Stage"), None);
        }
    }
}
