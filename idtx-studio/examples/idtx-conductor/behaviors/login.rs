//! Step 1: a local, behavior-owned login screen.
//!
//! The on-screen keyboard works with the same desktop gaze pointer as the rest
//! of this project. The raw password stays in transient widget input storage;
//! only a mask is written into the rendered USD widget. Login is asynchronous:
//! the UI keeps running while the host's policy-checked HTTP worker contacts Core.
use idtx_behavior_sdk::prelude::*;
use core::fmt::Write;

#[allow(dead_code)]
mod support;
use support::*;

#[derive(Default)]
pub struct Login {
    password_field: bool,
    keyboard_page: usize,
    pending: bool,
    cancelled: bool,
    auth_revision: u64,
}

#[behavior(kind = "runtime")]
impl Login {
    fn on_start(&mut self, ctx: &Ctx) -> Result<()> {
        // This is display/navigation state, never an authorization credential.
        ctx.level().set_state(SIGNED_IN_STATE, &[0])?;
        ctx.level().set_state(SESSION_STATE, &[])?;
        #[cfg(target_arch = "wasm32")]
        {
            for name in ["Username", "Password", "KeyboardPage", "Backspace", "Clear", "Login", "Cancel"] {
                ctx.widget().on_click(name, Self::clicked)?;
            }
            ctx.widget().on_panel_click(Self::key_clicked)?;
        }
        self.publish_keys(ctx)?;
        self.publish_fields(ctx)
    }

    fn clicked(&mut self, ctx: &Ctx, click: &WidgetClick) -> Result<()> {
        match click.element().as_str() {
            "Username" => self.password_field = false,
            "Password" => self.password_field = true,
            "KeyboardPage" => {
                self.keyboard_page = (self.keyboard_page + 1) % KEYS.len();
                self.publish_keys(ctx)?;
            }
            "Clear" | "Backspace" if !self.pending => {
                let name = self.field_name();
                let mut value = ctx.widget().value(name)?;
                if click.element().as_str() == "Clear" { value.clear(); } else { value.pop(); }
                ctx.widget().set_value(name, value.as_str())?;
            }
            "Login" if !self.pending => self.start_login(ctx)?,
            "Cancel" => {
                self.cancelled = true;
                // Keep the in-flight latch until its callback is retired. That
                // prevents an old callback from completing a newer login.
                auth::clear()?;
                ctx.widget().set_value("password", "")?;
                ctx.stage_edit().set_widget_value("Status", "Cancelled. Wait for the current request, then retry.")?;
            }
            _ => {}
        }
        self.publish_fields(ctx)
    }

    fn key_clicked(&mut self, ctx: &Ctx, click: &WidgetClick) -> Result<()> {
        if self.pending { return Ok(()); }
        let Some(character) = keyboard_character(self.keyboard_page, click.uv()) else { return Ok(()); };
        let name = self.field_name();
        let mut value = ctx.widget().value(name)?;
        if value.len() < 128 {
            let _ = value.try_push(char::from(character));
            ctx.widget().set_value(name, value.as_str())?;
        }
        self.publish_fields(ctx)
    }

    fn start_login(&mut self, ctx: &Ctx) -> Result<()> {
        let username = ctx.widget().value("username")?;
        let password = ctx.widget().value("password")?;
        if username.is_empty() || password.is_empty() {
            return ctx.stage_edit().set_widget_value("Status", "Choose each field and enter your Core credentials.");
        }
        let mut json = [0u8; 2048];
        let body = login_json(username.as_str(), password.as_str(), &mut json)
            .ok_or(ErrorCode::InvalidArgument)?;
        self.auth_revision = auth::revision();
        self.cancelled = false;
        net::post_json_async(LOGIN_URL, body, Self::on_login)?;
        self.pending = true;
        // The HTTP worker now owns its bounded request. Discard our input copy.
        ctx.widget().set_value("password", "")?;
        ctx.stage_edit().set_widget_value("Status", "Signing in to localhost:8080...")
    }

    fn on_login(&mut self, ctx: &Ctx, response: HttpResponse) -> Result<()> {
        self.pending = false;
        if self.cancelled || auth::revision() != self.auth_revision {
            return ctx.stage_edit().set_widget_value("Status", "Cancelled. You can sign in again.");
        }
        if !response.is_success() {
            return ctx.stage_edit().set_widget_value("Status", "Login failed. Check Core, username and password; retry.");
        }
        let mut buffer = [0u8; 4096];
        let length = response.read_body(&mut buffer);
        if length > buffer.len() {
            return ctx.stage_edit().set_widget_value("Status", "Core login response exceeds the input limit.");
        }
        let Some(token) = net::json_string_field(&buffer[..length], "access_token") else {
            return ctx.stage_edit().set_widget_value("Status", "Core did not return an access token.");
        };
        // One exact origin, shared by policy-aware HTTP, asset resolution and
        // the multiplayer host. Tokens never enter carried state or scene data.
        auth::set_token_for_host(CORE, token)?;
        ctx.widget().set_value("username", "")?;
        ctx.level().set_state(SIGNED_IN_STATE, &[1])?;
        ctx.stage_edit().set_widget_value("Status", "Signed in. Opening the multiplayer lobby...")?;
        ctx.level().goto("lobby")
    }

    fn field_name(&self) -> &'static str {
        if self.password_field { "password" } else { "username" }
    }

    fn publish_fields(&self, ctx: &Ctx) -> Result<()> {
        ctx.stage_edit().set_widget_value("UsernameValue", label_prefix(ctx.widget().value("username")?.as_str(), 48))?;
        let length = ctx.widget().value("password")?.len().min(48);
        let mask = [b'*'; 128];
        ctx.stage_edit().set_widget_value("PasswordValue", core::str::from_utf8(&mask[..length]).unwrap_or(""))?;
        ctx.stage_edit().set_widget_value("Field", if self.password_field { "Editing: PASSWORD" } else { "Editing: USERNAME" })
    }

    fn publish_keys(&self, ctx: &Ctx) -> Result<()> {
        for index in 0..32 {
            let mut name = ContextString::<16>::new();
            let _ = write!(name, "Key{index}");
            let character = KEYS[self.keyboard_page].get(index).copied();
            let mut label = ContextString::<8>::new();
            match character {
                Some(b' ') => { let _ = label.try_push_str("[space]"); }
                Some(byte) => { let _ = write!(label, "[{}]", char::from(byte)); }
                None => {}
            }
            ctx.stage_edit().set_widget_value(name.as_str(), label.as_str())?;
        }
        Ok(())
    }
}
