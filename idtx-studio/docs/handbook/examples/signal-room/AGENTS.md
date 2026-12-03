# Experience project contract

This directory is an experience project opened by the packaged IDTX Conductor
application. Do not assume access to IDTX Studio sources or engine build tools.
The developer should provide the location of the matching distributed handbook.
Resolve the following paths within its src directory before changing behavior:

- reference/agent-guide.md: coding-agent workflow and supported API contract.
- reference/behavior-sdk.md: public signatures, types, examples and limits.
- reference/behavior-host.md: capabilities, lifecycle and deferred operations.
- composition/project.md and composition/usd.md: manifest and layer contracts.
- composition/multiplayer.md: Core lifecycle, shared authority and presence when
  adding a networked extension to this local example.
- testing.md and delivery/cooking.md: validation and packaged acceptance.

If the handbook is unavailable, preserve this example's proven APIs and report
which additional API contract you need. Do not invent SDK methods or dependencies.

Project layout and ownership:

- project.toml uses schema version 1. All manifest paths are project-relative.
- levels/*.usda are Y-up, metre-unit level layers with defaultPrim World and
  customLayerData.idtx.stageKind = level. They reference reusable assets.
- assets/station.usda owns the common world and authored behavior source paths.
- behaviors/*.rs are single-file Rust inputs to Conductor's embedded compiler.
- input_map.toml keeps the built-in player's actions plus widgets.click.
- Generated build/ and .idtx/ contents are disposable; do not hand-stamp modules.

Behavior rules:

- Always begin behavior editing from Conductor's Inspector > Behavior with
  Create Behavior… or Edit Code. Use its generated VS Code workspace for
  rust-analyzer completion and syntax/type checks; use Set up rust-analyzer
  when prompted. A loose Rust file lacks the generated Cargo/SDK context.
- Let Conductor manage .idtx/behavior-ide/; use Regenerate Editor Workspace
  to repair it. Edit the original source and save all entry/helper files before
  checks or preview. Report any Inspector/editor checks you could not perform.
- For inherited bindings, edit shared code through the owning asset's Inspector
  or use Make Local Copy… for a distinct implementation. Helper modules and
  include data must stay inside the behavior source collection.
- One behavior per source module; annotate an inherent impl with
  #[behavior(kind = "runtime")] or kind = "editor". The USD kind must match.
- Use idtx_behavior_sdk::prelude::* and documented SDK reexports. There is no
  project Cargo.toml for adding arbitrary guest dependencies.
- Authored IdtxBehaviorAPI attributes grant capabilities and declare inputs.
  Rust imports alone do not grant host access. Verify capabilities after edits.
- Decode immutable JSON context with ctx.context(&mut scratch). Use
  ContextString<N> when values must outlive the scratch buffer. For serde derives,
  use #[serde(crate = "idtx_behavior_sdk::serde")]. No generic param getter exists.
- Resolve object bindings through composed USD relationships from ctx.entity().
  Check resolved, total/written/truncated and every target status. Console uses
  idtx:behavior:beacon; USD remaps its target during level composition. Named
  relative children remain useful for fixed asset structure. JSON paths do not
  gain relationship remapping.
- Authored context is fixed during a hook. A changed valid context reattaches
  at reconciliation, resetting fields and rerunning attachment/start hooks.
- Clip transport now includes release and status/read_status. Declare named
  actor clips in USD; inspect settled status and animation completion/failure
  events. Queue acceptance alone does not prove transport application.
- Curve queries use metre arc distances, explicit batch index and output frame.
  PointerSource, input Action.from_source, CaptureToken/on_input_capture and
  widget handle_from preserve independent desktop/left/right ownership.
- Widgets.handle returns occlusion. handle_from separates occluded from handled;
  child clicks and on_panel_click background events have distinct kinds.
- Hydrated USD content supplies world matrices. get_xform() has no hydrated USD
  fallback; use parent_relative_matrix() for effective local USD TRS.
  parent_world_matrix()/scene().usd_to_world() account for root units/up axis.
- Stage edits are deferred. New spawns are not immediately queryable. Use the
  documented spawn_reference_async callback and wait for terminal Ready/Failed.
- Register prototype IDs in project.toml; use ASCII identifiers such as specimen.
  StageEdit spawning uses registered IDs, with reference callbacks or payload
  polling. Core-catalog payload spawning instead uses the shared scene_edit API.
- Multiplayer requires matching remote-enabled hosts, project origin policy and
  Core permissions. Keep players/behaviors local; join an empty shared holder in
  the destination level. Wait for ready, then activate head-pose presence.
- scene_edit() routes live targets by authority. Poll its per-behavior Ticket;
  shared creation completes after Core acceptance and local projection. Never
  fall back to local writes or replay an edit with an unknown remote outcome.
- Reconnect requires fresh handles and presence activation. Complete leave()
  before clearing credentials/travelling; accepted shared content survives leave.
- Handles and behavior state end with level teardown. Carry bounded data through
  ctx.level() state and resolve fresh entities on attachment. This is no save file.
- Register widgets with panel-relative child names. WASM-only callback registries
  require #[cfg(target_arch = "wasm32")] around registration in native-testable code.
- Native multiplayer/scene-edit methods return Unsupported; other host wrappers
  are stubs. Native logic checks cannot establish
  rendering, host calls, input dispatch, spawn readiness or room travel.

Validation:

1. Save edited files and reopen the relevant layer in Conductor.
2. Run Behavior inspector Cargo Check, then Verify capabilities on each binding.
3. Use editor playback for a small behavior iteration, then Preview in Desktop
   for active-camera input, widgets and deferred edits. Use Preview in XR for XR.
4. Build the complete Desktop Experience and run Hub -> Lab -> Hub acceptance.
   Preview composes only the active stage; it does not prove multi-level travel.
5. Repeat acceptance on each actual target device with its supplied runtime.
6. Report what was tested and what requires developer interaction or hardware.
