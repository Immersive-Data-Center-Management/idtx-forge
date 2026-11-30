//! Private collaboration replicas and transient workspace payloads.
use super::StageService;
use crate::StageError;
use idtx_usd_sys::bridge::ffi;

impl StageService {
    /// Soft active-state opinion confined to the transient session layer.
    #[cfg(feature = "authoring")]
    pub fn set_session_active(&mut self, path: &str, active: bool) -> Result<(), StageError> {
        ffi::set_session_active(self.handle.pin_mut(), path, active)?;
        Ok(())
    }
    /// Snapshot the composed base into a unique retained anonymous layer. USD
    /// flattening resolves relative asset paths; two sessions never edit a shared
    /// resolver cache layer. Subsequent accepted operations update this replica.
    pub fn private_replica(&self) -> Result<Self, StageError> {
        let start = std::time::Instant::now();
        let handle = ffi::clone_private_stage(self.handle_ref()?)?;
        Self::finish_open(handle, start)
    }

    /// Install a payload in the workspace session layer. The caller MUST retain
    /// the replica for the entire mount lifetime. An empty layer removes only
    /// the transient payload opinion, preserving the authored empty holder.
    pub fn set_embedded_payload(
        &mut self,
        mount: &str,
        layer: &str,
        root: &str,
    ) -> Result<(), StageError> {
        ffi::set_embedded_payload(self.handle.pin_mut(), mount, layer, root)?;
        Ok(())
    }
}
