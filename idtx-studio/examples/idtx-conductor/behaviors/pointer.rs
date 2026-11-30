//! Local desktop gaze pointer. Nothing here enters the remote stage.
use idtx_behavior_sdk::prelude::*;

#[derive(Default)]
pub struct DesktopPointer;

#[behavior(kind = "runtime")]
impl DesktopPointer {
    fn on_update(&mut self, ctx: &Ctx, _dt: f32) -> Result<()> {
        let Some(camera) = ctx.camera() else { return Ok(()); };
        let options = RayOpts::new().interaction_only().block_widgets().max_distance(15.0);
        if let Some(hit) = ctx.scene().raycast(camera.ray.origin, camera.ray.forward, &options) {
            if hit.is_widget() {
                // The host performs hit testing and dispatches only a click edge.
                // Hovering a login button never sends a request.
                let _ = ctx.widgets().handle(hit);
            }
        }
        Ok(())
    }
}
