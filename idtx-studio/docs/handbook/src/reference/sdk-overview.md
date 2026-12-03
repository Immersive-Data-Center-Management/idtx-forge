# Find a behavior SDK API

The [public SDK reference](behavior-sdk.md) documents the packaged behavior APIs with complete examples. The [host contracts](behavior-host.md) explain attachment, capabilities, execution limits and deferred work. Use this page to reach the section you need. Coding agents should also read the [experience authoring contract](agent-guide.md).

| Task | Reference | Required grant / key constraint |
|---|---|---|
| Create a behavior and choose hooks | [Start a behavior](behavior-sdk.md#start-a-behavior), [lifecycle](behavior-sdk.md#lifecycle-signatures) | One annotated implementation per module; runtime/editor kind must match binding |
| Access the owning entity and current frame | [Ctx](behavior-sdk.md#ctx-entry-points) | Stage-scoped bindings have a null owning entity |
| Read/write transforms or visibility | [Entities and transforms](behavior-sdk.md#entities-and-transforms) | `scene_query` for parent-relative/basis helpers; `stage_edit` for local USD edits, `scene_edit()` for shared targets |
| Decode authored configuration | [Typed context](behavior-sdk.md#typed-contexts-and-custom-data) | Immutable bounded JSON snapshot; own strings retained after a hook |
| Read actions and handle edges | [Input](behavior-sdk.md#input) | `input`; declare actions on the attachment and define physical bindings in `input_map.toml` |
| Bind desktop keys beyond movement | [Physical keyboard bindings](behavior-sdk.md#desktop-physical-keyboard-bindings) | Latin letters, digits, punctuation, navigation/modifiers and F1–F12; physical actions rather than text input |
| Separate controller inputs or capture a modal menu | [Pointer sources and capture](behavior-sdk.md#pointer-sources-and-modal-input-capture) | `input`; explicit source; retained token acquired in `on_input_capture`; wait for neutral |
| Find children, cast rays and inspect data | [Scene queries](behavior-sdk.md#scene-queries) | `scene_query`; distinguish a miss from invalid handles |
| Bind to objects inside referenced assets | [Composed relationship targets](behavior-sdk.md#composed-relationship-targets) | `scene_query`; inspect completeness, status and revision instead of storing occurrence paths in JSON |
| Follow or sample authored USD paths | [Native BasisCurves by distance](behavior-sdk.md#native-basiscurves-by-distance) | `scene_query`; explicit batch index; distances in world metres; linear/cubic Bézier support |
| Author runtime USD opinions | [Session edits](behavior-sdk.md#session-edits) | `stage_edit`; edits reconcile at the session boundary |
| Spawn a registered reference or payload | [Prepared spawning](behavior-sdk.md#referencepayload-spawning-and-callbacks) | `stage_edit`; reference callbacks or reference/payload polling; wait for Ready |
| Create/edit a local or shared primitive | [Target-aware scene edits](behavior-sdk.md#target-aware-scene-edits) | Local `stage_edit` / shared `multiplayer` + Core edit rights; poll `Ticket`, decode `ReadyPrim` after creation |
| Spawn a Core catalog payload or apply an API schema | [Target-aware scene edits](behavior-sdk.md#target-aware-scene-edits) | Shared ready targets only in the current host; catalog asset paths differ from local prototype IDs |
| Update native instance placements, masks or fades | [PointInstancer controls](behavior-sdk.md#bounded-pointinstancer-updates) | `stage_edit` for ticketed USD changes, `overlay` for frame-local opacity; native signed IDs, not entities |
| Route panel input and receive button/background clicks | [Widgets](behavior-sdk.md#widgets), [widget layouts](widgets.md) | `widget`; WASM callback registry; handling and occlusion are distinct |
| Navigate/highlight widgets without a ray | [Direct navigation](behavior-sdk.md#panel-backgrounds-pointer-identity-and-direct-navigation) | `widget`; supply explicit source and confirmation action; `input` for reading actions |
| Size buttons or update captions/images | [Widget content](widgets.md#rectangular-button-size-and-numeric-precision), [session edits](behavior-sdk.md#session-edits) | Normalized button extents; `stage_edit` for button text and existing image elements |
| Read HMD/controller/hand poses | [XR](behavior-sdk.md#xr-poses-and-hand-tracking) | `xr_hmd`; test tracking/backend availability on the device |
| Suspend/resume a tracked body | [Physics](behavior-sdk.md#runtime-physics-control) | `physics`; runtime simulation and tracked body required |
| Draw temporary outlines and aim cues | [Feedback](behavior-sdk.md#transient-visual-feedback) | `overlay`; reissue per-frame feedback while needed |
| Emit/receive named events | [Events and animation](behavior-sdk.md#named-events-and-animation) | `events`; use `post` for a live target or explicit `broadcast`; deferred routing |
| Author reusable named animation actions | [Named clips and ownership](behavior-sdk.md#authored-named-clips-and-pose-ownership) | `playback`; versioned USD declaration; exclusive target ownership; release to resume timeline sampling |
| Play/stop an asset's composed timeline | [Asset timeline playback](behavior-sdk.md#asset-timeline-playback) | `playback`; collision-body placement owner; shared-asset sampling is local presentation only |
| Read animation status or handle completion | [Status and lifecycle events](behavior-sdk.md#status-and-animation-lifecycle-events) | `playback` for status, `events` for notices; compare run IDs; queue success is not application success |
| Travel or carry state across levels | [Level control](behavior-sdk.md#level-travel-and-carried-state) | `level_control`; cooked registry; instance handles do not cross levels |
| Browse/create/join/leave Core sessions | [Multiplayer SDK](behavior-sdk.md#multiplayer-lifecycle-and-presence), [workflow](../composition/multiplayer.md) | `multiplayer`, remote-enabled Runtime, origin policy and Core permissions; destination-owned join |
| Publish a head pose, inspect peers or reconnect | [Presence and recovery](../composition/multiplayer.md#presence-and-peer-presentation) | Explicit activation after join readiness; fresh handles and presence activation after reconnect |
| Fetch HTTP data or use credentials | [Async HTTP and auth](behavior-sdk.md#asynchronous-http-and-authentication) | `net`/`auth_write`, runtime features and project/origin policy |
| Interpret errors and test pure logic | [Errors and native tests](behavior-sdk.md#errors-logging-and-native-tests) | Native multiplayer/scene edits return `Unsupported`; stubs cannot validate host effects |

For Signal Room, begin with [the behavior chapter](../tutorial/03-behaviors.md).
For an optional symbol index, follow the [bundled-SDK Rustdoc instructions](behavior-sdk.md#errors-logging-and-native-tests).
The normal verification path uses Conductor's **Cargo Check** and
**Verify capabilities** controls, followed by runtime acceptance. It needs
the packaged app and its SDK; it does not need an engine checkout.
