# Add multiplayer to an experience

The behavior SDK provides Core-backed catalogs, session creation/join/leave,
shared scene edits and runtime participant presence. Your experience keeps its
player, menus and behaviors local and mounts the selected shared scene inside
an empty holder. This chapter describes that workflow for packaged Conductor;
the [SDK reference](../reference/behavior-sdk.md#multiplayer-lifecycle-and-presence)
lists exact methods, response shapes and limits.

| Data | Owner and lifetime |
|---|---|
| Local levels, player, input, widgets and behaviors | Your authored project and the current local Runtime session. |
| Shared scene content | Core session authority, projected through a private local replica. |
| Participant poses and peer visuals | Transient presence; not authored shared player prims or saved scene content. |

An HTTP USD reference only loads an asset. A multiplayer join additionally
establishes a membership, ordered synchronization and edit authority.
Likewise, `idtx:playerRole` and `serverAuthoritative` are behavior-dispatch
gates, not connection setup or a way to grant Core permissions.

## Prepare the package and Core connection

Use Conductor, SDK and target Runtime from a compatible release with **remote**
support and runtime authoring enabled. The packaged Runtime supplies that
native implementation; setting a project feature only declares a requirement.
ABI 3 alone does not establish the new imports or Core protocol compatibility.

For a login → lobby → workspace project, use three registered local levels.
Merge these settings into its manifest, keeping top-level fields before tables:

```toml
version = 1
name = "Shared Workspace"
default_stage = "levels/login.usda"
start_level = "levels/login.usda"
levels = ["levels/login.usda", "levels/lobby.usda", "levels/workspace.usda"]

[build]
extra_features = ["remote"]

[network]
allow = true
allowed_hosts = ["localhost"]
private_hosts = ["localhost"]
auth_origins = ["http://localhost:8080"]
max_response_mb = 1
max_asset_mb = 64
```

This is a configuration example, not a supplied three-level project. Create
the levels, player/input bindings and local UI through the normal authoring
workflow. Use **Build > Build Desktop Experience** to test the full flow;
active-level preview lacks its complete travel registry.

`localhost` addresses the machine running each client. For another computer or
a headset, configure the reachable Core host and its exact HTTP(S) origin,
including port, in both behavior configuration and project policy. Private/LAN
hosts need `private_hosts` as well as `allowed_hosts`. Do not pass an API path
or a stage-download URL as the SDK's `server` argument.

The current embedded contract requires Core profile **`embedded-v1`**, protected
collaboration root **`/World`**, and features `canonical_results_v1`,
`snapshot_v1`, `typed_attributes_v1`, `atomic_creation_v1`; runtime participation
also requires `runtime_presence_v1`. A mismatched mode/profile/feature set fails
validation rather than silently downgrading the session.

Grant capabilities to each local behavior according to its work:

| Work | Grants and additional requirements |
|---|---|
| Login HTTP and credential storage | `net`, `auth_write`, allowed endpoint and `auth_origins`. |
| Catalogs, lifecycle, presence and peer visuals | `multiplayer`; existing host credentials for the selected Core origin. |
| Shared content mutation | `multiplayer` plus Core membership `edit` permission. |
| Local menus/scene edits | `stage_edit`; `widget` for callbacks, `input` for action reads. |
| Resolve holders, player or created entities | `scene_query`. |
| Lobby/workspace travel and carried selection | `level_control`. |
| Instance-local asset playback | `playback`, with an eligible collision-body asset owner. |

Core permissions are separate from SDK grants: `read`, `edit`, `presence_read`,
`presence_publish` and `manage` authorize different operations. The current
runtime join requests a participant membership and requires presence publishing
permission even though pose publication starts later. Different accounts need
the relevant stage ACL entries; catalog visibility does not grant editing.

## Keep creation, membership and persistence explicit

| Choice | Contract |
|---|---|
| `SessionMode::CollaborativeRuntime` | Shared scene with optional explicit runtime presence activation; the convenience list/session/join methods select this mode. |
| `SessionMode::CollaborativeEdit` | Shared editing without runtime presence; use the `_mode` methods and matching stored session mode. |
| `Persistence::Persistent` | Core `persistent_workspace` content lifetime. |
| `Persistence::Ephemeral` | Core ephemeral content lifetime. |

Mode and persistence are independent. Creating a stage does not create a
session; creating a session does not join it. Two sessions over the same source
stage are separate shared domains. SDK creation sets `auto_commit = false`:
session persistence does not publish edits back to the source stage. The guest
API has no publish/checkpoint/end-session or ACL-management method.

Implement the local screens as a ticket-driven state machine:

1. **Login:** send asynchronous `POST /api/v1/auth/login` with the entered
   username/password. Validate the response, then store its `access_token`
   through `auth::set_token_for_host(core_origin, token)`. Keep editable secrets
   in transient fields/behavior memory. Ignore cancelled or superseded login
   completions using local state and `auth::revision()`.
2. **Lobby:** fetch bounded `list_stages` and `list_sessions` pages. Display
   the returned names/IDs and empty/error states. Disable repeated creation
   clicks while their request is pending.
3. **Create or select:** optionally `create_stage`, then `create_session` with
   explicit mode/persistence, or select an existing session. Validate that exact
   session with `session`/`session_mode` before travel. A stage creation can
   succeed even if session creation fails; refresh rather than recreating both.
4. **Travel:** carry only non-secret selection data. The destination workspace
   owns joining; a membership/ticket/handle should not cross level teardown.
5. **Workspace:** join at its authored holder, poll until ready, then offer
   shared edits and explicitly activate presence.

For example, these helpers carry the selection and admit the destination's
join. Call the first only after successful session validation, and retain/poll
the ticket returned by the second:

```rust
use idtx_behavior_sdk::prelude::*;
use idtx_behavior_sdk::multiplayer::Ticket;

fn enter_selected_workspace(ctx: &Ctx, server: &str, session_id: &str) -> Result<()> {
    ctx.level().set_state("core.origin", server.as_bytes())?;
    ctx.level().set_state("core.session_id", session_id.as_bytes())?;
    ctx.level().goto("workspace")
}

fn begin_workspace_join(ctx: &Ctx, mount_path: &str) -> Result<Ticket> {
    let mut server = [0u8; 2048];
    let mut session = [0u8; 128];
    let server_len = ctx.level().read_state("core.origin", &mut server)?
        .ok_or(ErrorCode::NotFound)?;
    let session_len = ctx.level().read_state("core.session_id", &mut session)?
        .ok_or(ErrorCode::NotFound)?;
    let server = core::str::from_utf8(&server[..server_len])
        .map_err(|_| BehaviorError(ErrorCode::TypeMismatch))?;
    let session = core::str::from_utf8(&session[..session_len])
        .map_err(|_| BehaviorError(ErrorCode::TypeMismatch))?;
    ctx.multiplayer().join(server, session, mount_path)
}
```

The first helper needs `level_control`; the second also needs `multiplayer`.
Use the [complete join-polling example](../reference/behavior-sdk.md#polling-and-response-contracts)
for response handling. Every terminal result must be consumed, including
failures. Requests/results reserve capacity until consumed or cancelled;
there are 16 outstanding/unconsumed tickets per behavior across multiplayer
and target-aware scene edits. Poll once per update instead of blocking a hook.

## Author the local mount

Add an empty holder beside your local controls in the workspace level. This
is a hierarchy fragment; attach your coordinator to `WorkspaceLogic`, and
author the UI separately:

```usda
def Xform "World"
{
    def Xform "Shared" {}
    def Xform "WorkspaceLogic" {}
    # Local floor, widgets and other experience content go beside Shared.
}
```

The holder must exist, be active and have **no children, references or payloads**
before joining. Keep its placement and ancestors static: animated/connected
transform or visibility properties and rigid-body placement are rejected.
Identity placement in a metre/Y-up workspace is the simplest starting point.
Presence additionally requires a rigid frame with positive uniform scale,
without shear/reflection. The host normalizes remote units/up-axis at the mount;
do not add a second conversion in behavior code.

Pass the actual composed holder path to `join`, according to how the level runs:

| Composition | Workspace holder path |
|---|---|
| Bare source level | `/World/Shared` |
| Combined single-level preview | `/World/Levels/workspace/Shared` |
| Cooked multi-level experience | `/World/level/Shared` |

JSON context strings do not remap through USD composition. Configure the correct
path for the running assembly and verify it resolves; use composed relationships
for other entity bindings. A missing holder is a join failure, not a request to
create one. Currently **one embedded mount per local session** is supported;
leave before joining another.

The live replica/payload belongs to the host and is absent from authored files
and cooked source assets. The mount and its ancestors are protected while it is
preparing/joined. Put behaviors outside that subtree: remote content cannot
install local behavior/input/player/level metadata, widget/compute prim types,
cameras, a PhysicsScene or rigid-body simulation. Geometry, materials, eligible
collision data and authored animation remain subject to Core's content policy
and host composition validation.

## Wait for usable shared content

```mermaid
sequenceDiagram
    participant B as Local workspace behavior
    participant H as Native host
    participant C as Core
    B->>H: join(origin, session_id, holder)
    H-->>B: admitted ticket
    H->>C: authenticated membership and synchronization
    C-->>H: authoritative snapshot and ordered edits
    H->>H: prepare assets, compose replica, project scene
    B->>H: poll(ticket)
    H-->>B: ready response
    B->>H: activate_presence(local head entity)
    H->>C: transient presence after activation acknowledgement
```

A connected socket is not a ready scene. Successful join/reconnect waits for
the initial authoritative content to be applied and projected. Use
`participants()` afterwards to distinguish `connected`, `ready`, the scene
`message`, and the independent `presence` status.

Use [target-aware scene edits](../reference/behavior-sdk.md#target-aware-scene-edits)
for shared changes. `spawn_primitive` and `spawn_payload` return tickets;
successful creation decodes to `ReadyPrim` with a canonical composed path and
local handle. Wait for that result before `set_transform`, `apply_api` or
`set_active`, and consume each follow-up ticket too. Shared payload creation
takes Core's catalog asset path; local `StageEdit::spawn_payload` instead takes
a registered project prototype ID and uses a different ticket lifecycle.

The host waits for Core acceptance, the authoritative echo, asset preparation
when needed, and local projection. A preparing/disconnected/unauthorized shared
target never falls back to a local substitute. `StageEdit`, `Entity::set_xform`
and local physics cannot override the authority boundary. Shared root placement
is protected; create beneath the holder and edit supported content roots.

For coordinate-safe edits, read `entity.parent_relative_matrix()` and convert
with `Transform::from_matrix`; it cancels the render-world and mount basis.
The resulting translation is in the parent's USD units, which can be remote
stage units rather than metres. Reacquire handles after reconnect or teardown.

## Presence and peer presentation

After runtime join readiness, call `activate_presence(local_head_entity)` and
poll its own ticket. The entity must belong to the locally controlled player.
With the supplied rigs, use `/World/Player/Head/Camera` for desktop and
`/World/Player/Camera` for XR; custom players must supply their corresponding
tracked head entity. Binding the player root instead publishes that root pose
as the head, omitting camera height/pitch/tracking offsets.

The current publisher sends **`nodes.head` only**, in the collaboration-root
frame. Core's optional hand-pose fields do not mean this SDK automatically
replicates controllers, hand joints, a full-body rig, input or Rust state.
Login, lobby movement and scene browsing publish no poses. Local player control
and local camera selection remain independent for each client.

The host paces publication, allowing one outstanding pose and at least 100 ms
after its acknowledgement before another. Rate limiting backs off from 250 ms
up to 2 seconds; an acknowledgement delayed by 2 seconds also triggers backoff
and a fresh sample rather than replaying old poses. Activation times out after
10 seconds. `presence.state` can be `inactive`, `activating`, `active`,
`throttled`, `delayed` or `failed`. Presence failure does not itself invalidate
the shared scene or its edit connection.

`participants()` contains up to 128 remote head-bearing participant records,
excluding self; it is not a complete account/membership catalog. Two processes
using the same account have distinct memberships. Optional peer visuals are
trusted local upright capsules positioned from those head poses; they contain
no peer behavior, input or camera. `avatars(false)` hides those visuals only.
`deactivate_presence()` stops your publication while keeping the scene joined.

For an animated shared asset, `ctx.animations().asset_on(collision_body)` can
play/stop its composed timeline locally while preserving outer placement.
This is [presentation-only playback](../reference/behavior-sdk.md#asset-timeline-playback),
not a synchronized peer animation clock. Named events/broadcasts also stay
within the local behavior host.

## Reconnect, leave and travel

On disconnect, stop submitting edits and mark shared handles/selection as
unavailable. `reconnect()` obtains fresh authoritative state for the selected
session. Wait for readiness, resolve new handles and activate presence again.
Peer-visual preference resets to the host's enabled default on the new domain.

A timeout or lost acknowledgement can leave a remote edit's outcome unknown.
Reconnect and inspect authoritative content; do not automatically replay a
create or transform. The behavior facade does not expose a mutation-receipt
query. Similarly, browse after uncertain stage/session creation before retrying.

For a normal exit, request `leave()` and poll to successful `state = "left"`
while the coordinator is alive and credentials still authorize cleanup. Leave
also cancels pending joins/work and unloads this client's mount. Then travel
to the lobby, or call `auth::clear()` and travel to login for sign-out. If leave
fails, retain credentials and show the diagnostic so cleanup can be retried.
Do not depend on a deferred request from `on_stop` being polled after teardown.

Leave does not end a session, publish its source, erase accepted shared content
or disconnect another user. Behavior teardown retires that behavior's tickets;
it is not a rollback of work Core already accepted. Local level state can carry
the origin/session ID for a later rejoin, but not tickets, memberships or entity
handles.

## Two-client acceptance

Build the complete experience with matching remote-enabled target runtimes.
Start two processes against the same Core server; using one existing account
in both is sufficient for the initial membership-isolation check.

1. In A, authenticate, create a stage and a persistent runtime session, then
   enter the workspace. Verify selected session ID and scene readiness.
2. In B, authenticate, refresh catalogs and join that exact session. Confirm
   the local camera/input remain independent in both clients.
3. Activate presence in both. Move/turn each player and check the other's head
   presentation and remote-participant count. Test XR head offsets on-device.
4. Create a shared primitive in A, wait for Ready, then move its returned
   handle. Both clients and a later joiner should see the accepted placement.
5. Spawn an eligible catalog payload and apply a supported API schema. Wait
   for projection before querying descendants or starting asset playback.
6. Hide A's peer visuals: B should still see A. Deactivate A's presence: shared
   editing should remain usable while its pose publication stops.
7. Interrupt connectivity during an edit. Show the failure/uncertain state,
   reconnect explicitly and verify fresh handles without duplicate creation.
8. Leave/sign out in A. B stays joined. Rejoin the persistent session and verify
   its accepted shared objects remain. Test denied editing with a read-only ACL.
9. Repeat with two sessions over one source stage; their content/presence must
   remain isolated. Exercise mixed units/up-axis and menu redraws to check
   placement normalization is applied once.

Record Conductor/SDK/Runtime and Core releases, session mode/profile, actions
and observed outcomes. Native SDK multiplayer/scene-edit methods return
`Unsupported`; compilation, import checks and a local render cannot establish
two-client synchronization. See [testing](../testing.md) and
[troubleshooting](../operations.md) for the remaining package/device boundaries.
