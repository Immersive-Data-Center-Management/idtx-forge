//! Conversion between the open [`IdtxProject`] manifest and the UI-neutral
//! [`ProjectSettingsState`] edited by the "Project ▸ Settings…" modal.
//!
//! `idtx-editor-ui` deliberately does not depend on `idtx-project`, so this
//! shell-side module owns the manifest↔state mapping and the mandatory-field
//! validation. The dialog widget itself lives in
//! [`idtx_editor_ui::project_settings`].

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use idtx_editor_ui::project_settings::{ProjectSettingsState, RuntimePrototypeRow};
use idtx_project::{IdtxProject, ProjectManifest, RuntimePrototypeConfig};
mod discovery;
pub(crate) use discovery::DiscoveryCache;

/// Normalize a path to a forward-slash string (invariant across platforms),
/// matching the on-disk TOML form produced by `idtx-project`.
fn norm(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// Every project-relative USD file in the project, forward-slashed and sorted,
/// for the runtime-prototype asset dropdown. `list_assets` lists a single
/// directory, so this walks the tree depth-first from the project root (hidden
/// dirs and `project.toml` are skipped by `list_assets`). A depth cap guards
/// against a pathological tree; duplicates are removed.
pub(crate) fn project_usd_files(project: &IdtxProject) -> Vec<String> {
    const MAX_DEPTH: usize = 16;
    let mut out: Vec<String> = Vec::new();
    // Stack of project-relative directories still to visit (empty = root).
    let mut stack: Vec<(PathBuf, usize)> = vec![(PathBuf::new(), 0)];
    while let Some((dir, depth)) = stack.pop() {
        for entry in project.list_assets(&dir) {
            if entry.is_dir {
                if depth < MAX_DEPTH {
                    stack.push((entry.rel_path, depth + 1));
                }
            } else if entry.kind.is_stage() {
                out.push(norm(&entry.rel_path));
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

/// The asset's root-level prim paths (`/`-prefixed), for a prototype row's prim
/// dropdown: the authored `defaultPrim` first (if any), then every root `def`
/// prim, de-duplicated. Reads only the asset's **root layer** (cheap, no stage
/// composition) via [`idtx_usd::read_stage_root_prims`]. Returns empty when
/// there is no project, the path is blank / escapes the sandbox, or the file
/// cannot be read as a layer — the UI then simply offers no suggestions.
pub(crate) fn root_prim_options(project: &IdtxProject, asset_rel: &str) -> Vec<String> {
    let asset_rel = asset_rel.trim();
    if asset_rel.is_empty() {
        return Vec::new();
    }
    let Some(abs) = project.project_root().resolve_relative(Path::new(asset_rel)) else {
        return Vec::new();
    };
    let prims = match idtx_usd::read_stage_root_prims(&abs) {
        Ok(p) => p,
        Err(e) => {
            tracing::warn!(error = %e, asset = asset_rel, "couldn't read runtime-prototype asset root prims");
            return Vec::new();
        }
    };
    let mut out: Vec<String> = Vec::new();
    if let Some(default) = prims.default_prim.as_deref() {
        out.push(format!("/{default}"));
    }
    for name in &prims.root_def_prims {
        let path = format!("/{name}");
        if !out.contains(&path) {
            out.push(path);
        }
    }
    out
}

/// Build dialog state from the manifest; discovery suggestions arrive off-thread.
pub(crate) fn state_from_project(project: &IdtxProject) -> ProjectSettingsState {
    let m = project.manifest();

    let opt_path = |p: &Option<PathBuf>| p.as_deref().map(norm).unwrap_or_default();

    ProjectSettingsState {
        name: m.name.clone(),
        default_stage: m.default_stage.as_deref().map(norm),

        msaa: m.build.msaa.unwrap_or(0),
        target_fps: m.build.target_fps.unwrap_or(90),

        loose_levels: m.build.loose_levels,
        embed_dev_token: m.build.embed_dev_token,

        android_jdk: opt_path(&m.build.android.jdk),
        android_sdk: opt_path(&m.build.android.sdk),
        android_ndk: opt_path(&m.build.android.ndk),
        android_texture_quality: m
            .build
            .android
            .texture_quality
            .map(|q| q.as_token().to_owned())
            .unwrap_or_default(),

        visionos_identity: m.build.visionos.identity.clone().unwrap_or_default(),
        visionos_provisioning_profile: opt_path(&m.build.visionos.provisioning_profile),
        visionos_bundle_id: m.build.visionos.bundle_id.clone().unwrap_or_default(),
        visionos_team_id: m.build.visionos.team_id.clone().unwrap_or_default(),
        visionos_texture_quality: m
            .build
            .visionos
            .texture_quality
            .map(|q| q.as_token().to_owned())
            .unwrap_or_default(),

        // `None` = use the built-in player; a set value is a project-relative
        // `stageKind = "player"` stage.
        player_stage: m.player_stage.as_deref().map(norm),

        // Level transition: project-relative start/transfer level + the
        // shared sublayers injected into every per-level assembly. Per-level
        // spawn is authored in the level stage, not here.
        start_level: m.start_level.as_deref().map(norm),
        transfer_level: m.transfer_level.as_deref().map(norm),
        shared_sublayers: m.shared_sublayers.iter().map(|p| norm(p)).collect(),
        new_shared_sublayer: String::new(),

        network_allow: m.network.allow,
        network_allowed_hosts: m.network.allowed_hosts.join("\n"),
        network_private_hosts: m.network.private_hosts.join("\n"),
        network_auth_origins: m.network.auth_origins.join("\n"),
        network_max_response_mb: m.network.max_response_mb,
        network_max_asset_mb: m.network.max_asset_mb,
        audio_input: m.audio.input,
        audio_output: m.audio.output,
        audio_microphone_purpose: m.audio.microphone_purpose.clone(),
        audio_max_inputs: m.audio.max_inputs,
        audio_max_outputs: m.audio.max_outputs,
        audio_owner_buffers: m.audio.owner_buffers,

        behavior_queue_bytes: m.behavior.limits.queue_bytes,
        behavior_argument_bytes: m.behavior.limits.argument_bytes,
        behavior_http_response_bytes: m.behavior.limits.http_response_bytes,
        behavior_http_inflight: m.behavior.limits.http_inflight,

        // Runtime prototypes: the keyed `[runtime_prototypes]` table flattened
        // into ordered rows (BTreeMap iteration is key-sorted, giving a stable
        // display order). Suggestions arrive from the background discovery cache.
        runtime_prototypes: m
            .runtime_prototypes
            .iter()
            .map(|(key, cfg)| {
                let asset = norm(&cfg.asset);
                RuntimePrototypeRow {
                    prim_options: Vec::new(),
                    key: key.clone(),
                    asset,
                    prim: cfg.prim.clone(),
                }
            })
            .collect(),
        asset_options: Vec::new(),

        stage_options: Vec::new(),
        validation_errors: Vec::new(),

        // Level rows + authoring flag are refreshed by the shell each frame while
        // the dialog is open (see `render.rs`); seed them empty here.
        level_rows: Vec::new(),
        level_browser_state: idtx_editor_ui::level_browser::LevelBrowserState::default(),
        level_authoring: false,
    }
}

/// Turn an optional dropdown value into a non-empty `Option<PathBuf>`.
fn to_opt_path(value: Option<&String>) -> Option<PathBuf> {
    value
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

/// Turn a text box into a non-empty `Option<String>` (blank = unset).
fn to_opt_string(value: &str) -> Option<String> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// Turn a text box into a non-empty `Option<PathBuf>` (blank = unset).
fn to_opt_path_str(value: &str) -> Option<PathBuf> {
    to_opt_string(value).map(PathBuf::from)
}

/// Apply the edited state onto `manifest`, or return the list of missing
/// mandatory fields (leaving `manifest` untouched) when validation fails.
///
/// # Errors
/// Returns `Err(messages)` when a mandatory field (name) is empty — the same
/// messages shown in the dialog.
pub(crate) fn apply_state_to_manifest(
    state: &ProjectSettingsState,
    manifest: &mut ProjectManifest,
) -> Result<(), Vec<String>> {
    let missing = state.missing_mandatory();
    if !missing.is_empty() {
        return Err(missing);
    }
    let auth_origins: Vec<String> = state.network_auth_origins.lines().map(str::trim)
        .filter(|s| !s.is_empty()).map(str::to_owned).collect();
    idtx_auth::AuthScopes::parse(&auth_origins).map_err(|e| vec![format!("Credential origins: {e}")])?;
    let audio = idtx_project::AudioConfig {
        input: state.audio_input, output: state.audio_output,
        microphone_purpose: state.audio_microphone_purpose.trim().into(),
        max_inputs: state.audio_max_inputs, max_outputs: state.audio_max_outputs,
        owner_buffers: state.audio_owner_buffers, minimum_media_version: 1,
    };
    audio.validate().map_err(|e| vec![format!("Audio: {e}")])?;

    // ── Runtime prototypes ── fold the ordered rows into the manifest's keyed
    // `BTreeMap`, enforcing a unique, non-blank key per row. Built up-front (like
    // the credential-origin parse above) so a rejected table leaves `manifest`
    // untouched. Fully-blank rows (an "Add" the user never filled in) are skipped.
    let runtime_prototypes = build_runtime_prototypes(&state.runtime_prototypes)?;

    // ── General ──
    state.name.trim().clone_into(&mut manifest.name);
    manifest.default_stage = to_opt_path(state.default_stage.as_ref());

    // ── Rendering ── (0 is a valid "disabled" value per the dialog spec)
    manifest.build.msaa = Some(state.msaa);
    manifest.build.target_fps = Some(state.target_fps);

    // ── Cooking / Android ──
    manifest.build.loose_levels = state.loose_levels;
    manifest.build.embed_dev_token = state.embed_dev_token;
    manifest.build.android.jdk = to_opt_path_str(&state.android_jdk);
    manifest.build.android.sdk = to_opt_path_str(&state.android_sdk);
    manifest.build.android.ndk = to_opt_path_str(&state.android_ndk);
    manifest.build.android.texture_quality =
        idtx_project::TextureQuality::from_token(&state.android_texture_quality);

    // ── Cooking / VisionOS ──
    manifest.build.visionos.identity = to_opt_string(&state.visionos_identity);
    manifest.build.visionos.provisioning_profile =
        to_opt_path_str(&state.visionos_provisioning_profile);
    manifest.build.visionos.bundle_id = to_opt_string(&state.visionos_bundle_id);
    manifest.build.visionos.team_id = to_opt_string(&state.visionos_team_id);
    manifest.build.visionos.texture_quality =
        idtx_project::TextureQuality::from_token(&state.visionos_texture_quality);

    // ── Player ── blank = built-in default (unset).
    manifest.player_stage = to_opt_path(state.player_stage.as_ref());

    // ── Level transition ── blank/none → unset; empty list → clean manifest.
    // Order is preserved and blanks dropped; the add-row widget already rejects
    // duplicates, so no extra dedup is needed here.
    manifest.start_level = to_opt_path(state.start_level.as_ref());
    manifest.transfer_level = to_opt_path(state.transfer_level.as_ref());
    manifest.shared_sublayers = state
        .shared_sublayers
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .collect();

    // ── Network ── parse the newline-separated host list; blank = deny-all.
    manifest.network.allow = state.network_allow;
    manifest.network.allowed_hosts = state
        .network_allowed_hosts
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    manifest.network.max_response_mb = state.network_max_response_mb;
    manifest.network.max_asset_mb = state.network_max_asset_mb;
    manifest.network.private_hosts = state.network_private_hosts.lines().map(str::trim)
        .filter(|s| !s.is_empty()).map(str::to_owned).collect();
    manifest.network.auth_origins = auth_origins;
    manifest.audio = audio;

    // ── Behavior ── per-instance work-budget caps; 0 = runtime default.
    manifest.behavior.limits.queue_bytes = state.behavior_queue_bytes;
    manifest.behavior.limits.argument_bytes = state.behavior_argument_bytes;
    manifest.behavior.limits.http_response_bytes = state.behavior_http_response_bytes;
    manifest.behavior.limits.http_inflight = state.behavior_http_inflight;

    // ── Runtime prototypes ── validated + deduplicated above.
    manifest.runtime_prototypes = runtime_prototypes;

    Ok(())
}

/// Fold the dialog's ordered prototype rows into the manifest's keyed
/// `[runtime_prototypes]` table, enforcing that every stored `key` is a unique,
/// non-blank, valid identifier and that each entry's asset/prim validate.
///
/// Fully-blank rows are skipped so an unfilled "Add" row is not an error.
/// Returns the collected validation messages (one per offending row) on failure,
/// in the same shape the dialog shows for other sections.
fn build_runtime_prototypes(
    rows: &[RuntimePrototypeRow],
) -> Result<BTreeMap<String, RuntimePrototypeConfig>, Vec<String>> {
    let mut table: BTreeMap<String, RuntimePrototypeConfig> = BTreeMap::new();
    let mut errors: Vec<String> = Vec::new();
    for row in rows {
        let key = row.key.trim();
        let asset = row.asset.trim();
        let prim = row.prim.trim();
        // Skip an abandoned, entirely-empty row.
        if key.is_empty() && asset.is_empty() && prim.is_empty() {
            continue;
        }
        if key.is_empty() {
            errors.push("Runtime prototypes: a row is missing its key.".to_owned());
            continue;
        }
        let cfg = RuntimePrototypeConfig {
            asset: PathBuf::from(asset),
            prim: prim.to_owned(),
        };
        // Reuse the manifest's own identifier/prim/path rules so the dialog
        // rejects the same registrations `project.toml` would refuse on load.
        if let Err(e) = cfg.validate(key) {
            errors.push(format!("Runtime prototype \"{key}\": {e}"));
            continue;
        }
        if table.insert(key.to_owned(), cfg).is_some() {
            errors.push(format!(
                "Runtime prototypes: key \"{key}\" is used more than once."
            ));
        }
    }
    if errors.is_empty() {
        Ok(table)
    } else {
        Err(errors)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_state() -> ProjectSettingsState {
        ProjectSettingsState {
            name: "Demo".to_owned(),
            default_stage: Some("stages/level1.usda".to_owned()),
            msaa: 0,
            target_fps: 72,
            android_jdk: "C:/jdk-17".to_owned(),
            player_stage: Some("stages/player.usda".to_owned()),
            ..ProjectSettingsState::default()
        }
    }

    #[test]
    fn apply_writes_scalar_and_player_fields() {
        let mut m = ProjectManifest::new("old");
        apply_state_to_manifest(&valid_state(), &mut m).unwrap();
        assert_eq!(m.name, "Demo");
        assert_eq!(m.default_stage, Some(PathBuf::from("stages/level1.usda")));
        assert_eq!(m.build.msaa, Some(0));
        assert_eq!(m.build.target_fps, Some(72));
        assert_eq!(m.build.android.jdk, Some(PathBuf::from("C:/jdk-17")));
        assert_eq!(m.player_stage, Some(PathBuf::from("stages/player.usda")));
    }

    #[test]
    fn apply_writes_network_fields() {
        let mut state = valid_state();
        state.network_allow = true;
        state.network_allowed_hosts = "api.example.com\n*.data.org\n".to_owned();
        state.network_auth_origins = "https://api.example.com:8443\nhttps://*.data.org\n".into();
        state.network_max_response_mb = 4;
        state.network_private_hosts = " api.example.com\n\n".into();
        state.network_max_asset_mb = 64;
        let mut m = ProjectManifest::new("x");
        apply_state_to_manifest(&state, &mut m).unwrap();
        assert!(m.network.allow);
        assert_eq!(
            m.network.allowed_hosts,
            vec!["api.example.com", "*.data.org"]
        );
        assert_eq!(m.network.max_response_mb, 4);
        assert_eq!(m.network.private_hosts, ["api.example.com"]);
        assert_eq!(m.network.max_asset_mb, 64);
        assert_eq!(m.network.auth_origins, ["https://api.example.com:8443", "https://*.data.org"]);
    }

    #[test]
    fn behavior_limits_round_trip_through_state() {
        // state → manifest applies the caps …
        let mut state = valid_state();
        state.behavior_queue_bytes = 4 * 1024 * 1024;
        state.behavior_argument_bytes = 512 * 1024;
        state.behavior_http_response_bytes = 64 * 1024;
        state.behavior_http_inflight = 4;
        let mut m = ProjectManifest::new("x");
        apply_state_to_manifest(&state, &mut m).unwrap();
        assert_eq!(m.behavior.limits.queue_bytes, 4 * 1024 * 1024);
        assert_eq!(m.behavior.limits.argument_bytes, 512 * 1024);
        assert_eq!(m.behavior.limits.http_response_bytes, 64 * 1024);
        assert_eq!(m.behavior.limits.http_inflight, 4);

        // … and manifest → state reads them back.
        let dir = scratch("behavior-limits");
        let project = IdtxProject::create(&dir, m).unwrap();
        let back = state_from_project(&project);
        assert_eq!(back.behavior_queue_bytes, 4 * 1024 * 1024);
        assert_eq!(back.behavior_argument_bytes, 512 * 1024);
        assert_eq!(back.behavior_http_response_bytes, 64 * 1024);
        assert_eq!(back.behavior_http_inflight, 4);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn texture_quality_maps_both_ways_for_device_targets() {
        use idtx_project::TextureQuality;
        let mut state = valid_state();
        state.android_texture_quality = "full_resolution".to_owned();
        state.visionos_texture_quality = "inspector".to_owned();
        let mut m = ProjectManifest::new("x");
        apply_state_to_manifest(&state, &mut m).unwrap();
        assert_eq!(
            m.build.android.texture_quality,
            Some(TextureQuality::FullResolution)
        );
        assert_eq!(
            m.build.visionos.texture_quality,
            Some(TextureQuality::Inspector)
        );
        // A blank selection clears the override (device default applies at cook).
        let mut cleared = valid_state();
        cleared.android_texture_quality = String::new();
        let mut m2 = ProjectManifest::new("x");
        apply_state_to_manifest(&cleared, &mut m2).unwrap();
        assert_eq!(m2.build.android.texture_quality, None);
        // Round-trip from a manifest back into the dialog state.
        let project = idtx_project::IdtxProject::create(
            &std::env::temp_dir().join(format!("idtx-texq-{}", std::process::id())),
            m,
        )
        .unwrap();
        let back = state_from_project(&project);
        assert_eq!(back.android_texture_quality, "full_resolution");
        assert_eq!(back.visionos_texture_quality, "inspector");
    }

    #[test]
    fn invalid_credential_origins_do_not_partially_change_project_settings() {
        let mut state = valid_state();
        state.network_auth_origins = "https://api.example.com/path".into();
        let mut manifest = ProjectManifest::new("keep");
        assert!(apply_state_to_manifest(&state, &mut manifest).is_err());
        assert_eq!(manifest.name, "keep");
        assert!(manifest.network.auth_origins.is_empty());
    }

    #[test]
    fn apply_strips_blank_network_host_lines() {
        let mut state = valid_state();
        state.network_allow = false;
        state.network_allowed_hosts = "  \napi.example.com\n  \n".to_owned();
        let mut m = ProjectManifest::new("x");
        apply_state_to_manifest(&state, &mut m).unwrap();
        // allow is false but host list still parsed (deny-all despite hosts).
        assert!(!m.network.allow);
        assert_eq!(m.network.allowed_hosts, vec!["api.example.com"]);
    }

    #[test]
    fn apply_rejects_missing_name() {
        let mut state = valid_state();
        state.name = "  ".to_owned();
        let mut m = ProjectManifest::new("keep");
        let err = apply_state_to_manifest(&state, &mut m).unwrap_err();
        assert_eq!(err.len(), 1);
        // Manifest left untouched on failure.
        assert_eq!(m.name, "keep");
    }

    #[test]
    fn blank_optionals_become_none() {
        let mut state = valid_state();
        state.default_stage = Some("   ".to_owned());
        state.android_jdk = String::new();
        state.visionos_identity = String::new();
        state.player_stage = Some("  ".to_owned());
        let mut m = ProjectManifest::new("x");
        apply_state_to_manifest(&state, &mut m).unwrap();
        assert_eq!(m.default_stage, None);
        assert_eq!(m.build.android.jdk, None);
        assert_eq!(m.build.visionos.identity, None);
        assert_eq!(m.player_stage, None, "blank player stage = built-in default");
    }

    #[test]
    fn unset_player_stage_uses_builtin() {
        let mut state = valid_state();
        state.player_stage = None;
        let mut m = ProjectManifest::new("x");
        apply_state_to_manifest(&state, &mut m).unwrap();
        assert_eq!(m.player_stage, None);
    }

    #[test]
    fn apply_writes_transition_fields() {
        let mut state = valid_state();
        state.start_level = Some("stages/forest.usda".to_owned());
        state.transfer_level = Some("stages/_transfer.usda".to_owned());
        state.shared_sublayers = vec![
            "stages/_globals/a.usda".to_owned(),
            "stages/_globals/b.usda".to_owned(),
        ];
        let mut m = ProjectManifest::new("x");
        apply_state_to_manifest(&state, &mut m).unwrap();
        assert_eq!(m.start_level, Some(PathBuf::from("stages/forest.usda")));
        assert_eq!(m.transfer_level, Some(PathBuf::from("stages/_transfer.usda")));
        assert_eq!(
            m.shared_sublayers,
            vec![
                PathBuf::from("stages/_globals/a.usda"),
                PathBuf::from("stages/_globals/b.usda"),
            ],
            "order preserved"
        );
    }

    #[test]
    fn blank_transition_fields_become_none_and_empty() {
        let mut state = valid_state();
        state.start_level = Some("   ".to_owned());
        state.transfer_level = None;
        // Blank entries are dropped; an all-blank list collapses to empty.
        state.shared_sublayers = vec![String::new(), "  ".to_owned()];
        let mut m = ProjectManifest::new("x");
        apply_state_to_manifest(&state, &mut m).unwrap();
        assert_eq!(m.start_level, None, "blank start level = unset");
        assert_eq!(m.transfer_level, None, "unset transfer level stays None");
        assert!(
            m.shared_sublayers.is_empty(),
            "blank-only shared list → clean manifest"
        );
    }

    #[test]
    fn state_from_project_round_trips_transition_fields() {
        // manifest → state → manifest preserves the transition fields.
        let dir = scratch("transition");
        let mut manifest = ProjectManifest::new("Trans");
        manifest.start_level = Some(PathBuf::from("stages/forest.usda"));
        manifest.transfer_level = Some(PathBuf::from("stages/_transfer.usda"));
        manifest.shared_sublayers = vec![PathBuf::from("stages/_globals/prototypes.usda")];
        let project = IdtxProject::create(&dir, manifest).unwrap();

        let state = state_from_project(&project);
        assert_eq!(state.start_level.as_deref(), Some("stages/forest.usda"));
        assert_eq!(state.transfer_level.as_deref(), Some("stages/_transfer.usda"));
        assert_eq!(state.shared_sublayers, vec!["stages/_globals/prototypes.usda"]);
        assert!(state.new_shared_sublayer.is_empty());

        let mut out = ProjectManifest::new("x");
        apply_state_to_manifest(&state, &mut out).unwrap();
        assert_eq!(out.start_level, Some(PathBuf::from("stages/forest.usda")));
        assert_eq!(out.transfer_level, Some(PathBuf::from("stages/_transfer.usda")));
        assert_eq!(
            out.shared_sublayers,
            vec![PathBuf::from("stages/_globals/prototypes.usda")]
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn runtime_prototypes_round_trip_through_state() {
        // manifest → state → manifest preserves the keyed table, and the rows
        // arrive key-sorted (BTreeMap iteration order).
        let dir = scratch("proto-rt");
        let mut manifest = ProjectManifest::new("Proto");
        manifest.runtime_prototypes.insert(
            "widget".to_owned(),
            RuntimePrototypeConfig { asset: PathBuf::from("assets/widget.usda"), prim: "/Widget".to_owned() },
        );
        manifest.runtime_prototypes.insert(
            "panel".to_owned(),
            RuntimePrototypeConfig { asset: PathBuf::from("assets/panel.usda"), prim: "/Panel".to_owned() },
        );
        let project = IdtxProject::create(&dir, manifest).unwrap();

        let state = state_from_project(&project);
        assert_eq!(
            state.runtime_prototypes.iter().map(|r| r.key.as_str()).collect::<Vec<_>>(),
            vec!["panel", "widget"],
            "rows are key-sorted"
        );
        assert_eq!(state.runtime_prototypes[0].asset, "assets/panel.usda");
        assert_eq!(state.runtime_prototypes[0].prim, "/Panel");

        let mut out = ProjectManifest::new("x");
        apply_state_to_manifest(&state, &mut out).unwrap();
        assert_eq!(out.runtime_prototypes, project.manifest().runtime_prototypes);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn apply_rejects_duplicate_prototype_keys() {
        let mut state = valid_state();
        state.runtime_prototypes = vec![
            RuntimePrototypeRow { key: "panel".into(), asset: "assets/a.usda".into(), prim: "/A".into(), ..Default::default() },
            RuntimePrototypeRow { key: "panel".into(), asset: "assets/b.usda".into(), prim: "/B".into(), ..Default::default() },
        ];
        let mut m = ProjectManifest::new("keep");
        let err = apply_state_to_manifest(&state, &mut m).unwrap_err();
        assert!(err.iter().any(|e| e.contains("more than once")), "{err:?}");
        // Manifest left untouched on failure.
        assert_eq!(m.name, "keep");
        assert!(m.runtime_prototypes.is_empty());
    }

    #[test]
    fn apply_rejects_prototype_row_missing_key() {
        let mut state = valid_state();
        state.runtime_prototypes = vec![RuntimePrototypeRow {
            key: "  ".into(),
            asset: "assets/a.usda".into(),
            prim: "/A".into(),
            ..Default::default()
        }];
        let mut m = ProjectManifest::new("keep");
        let err = apply_state_to_manifest(&state, &mut m).unwrap_err();
        assert!(err.iter().any(|e| e.contains("missing its key")), "{err:?}");
        assert!(m.runtime_prototypes.is_empty());
    }

    #[test]
    fn apply_rejects_invalid_prototype_registration() {
        // An escaping asset path must be refused with the manifest's own rule.
        let mut state = valid_state();
        state.runtime_prototypes = vec![RuntimePrototypeRow {
            key: "panel".into(),
            asset: "../escape.usda".into(),
            prim: "/Panel".into(),
            ..Default::default()
        }];
        let mut m = ProjectManifest::new("keep");
        assert!(apply_state_to_manifest(&state, &mut m).is_err());
        assert!(m.runtime_prototypes.is_empty());
    }

    #[test]
    fn apply_skips_blank_prototype_rows() {
        // A fully-blank row (abandoned "Add") is ignored, not an error.
        let mut state = valid_state();
        state.runtime_prototypes = vec![
            RuntimePrototypeRow::default(),
            RuntimePrototypeRow { key: "panel".into(), asset: "assets/p.usda".into(), prim: "/Panel".into(), ..Default::default() },
        ];
        let mut m = ProjectManifest::new("x");
        apply_state_to_manifest(&state, &mut m).unwrap();
        assert_eq!(m.runtime_prototypes.len(), 1);
        assert!(m.runtime_prototypes.contains_key("panel"));
    }

    #[test]
    fn project_usd_files_walks_recursively_and_filters() {
        let dir = scratch("usd-walk");
        let project = IdtxProject::create(&dir, ProjectManifest::new("Walk")).unwrap();
        let root = project.root();
        std::fs::write(root.join("top.usda"), "#usda 1.0\n").unwrap();
        std::fs::create_dir_all(root.join("stages")).unwrap();
        std::fs::write(root.join("stages/main.usda"), "#usda 1.0\n").unwrap();
        std::fs::create_dir_all(root.join("assets/props")).unwrap();
        std::fs::write(root.join("assets/props/panel.usda"), "#usda 1.0\n").unwrap();
        // A non-USD file and a hidden dir must be excluded.
        std::fs::write(root.join("assets/notes.txt"), "x").unwrap();
        std::fs::create_dir_all(root.join(".hidden")).unwrap();
        std::fs::write(root.join(".hidden/secret.usda"), "#usda 1.0\n").unwrap();

        let files = project_usd_files(&project);
        assert_eq!(
            files,
            vec![
                "assets/props/panel.usda".to_owned(),
                "stages/main.usda".to_owned(),
                "top.usda".to_owned(),
            ],
            "recursive, sorted, forward-slashed; non-USD and hidden-dir files excluded"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Unique scratch dir under the system temp dir (no `tempfile` dep).
    fn scratch(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "idtx-projsettings-{tag}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
}
