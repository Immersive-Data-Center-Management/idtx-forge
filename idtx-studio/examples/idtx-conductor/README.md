# Conductor desktop multiplayer

A small Conductor experience that signs in to **IDTX Core at http://localhost:8080**, browses its authorized stages and runtime sessions, and enters a shared session with a locally controlled desktop player. This is a project for the Conductor authoring application; its desktop application is produced by Conductor's normal cook/package flow.

The three local levels make the complete flow easy to inspect:

1. **Login:** enter credentials into a widget and authenticate with Core.
2. **Lobby:** create a new stage and session, start a session from an eligible stage, or join a listed session.
3. **Workspace:** mount the selected session, wait for its initial content to become usable, and activate desktop participant presence. Leave returns to the lobby; sign out also clears credentials.

## Build and run

Use Conductor, its SDK and a desktop Runtime built from the same Studio revision. Both native applications need the **remote** feature. From the Studio workspace, with the normal native OpenUSD build environment configured:

~~~powershell
cargo build -p idtx-runtime --features remote
cargo run -p idtx-conductor --features remote -- examples/idtx-conductor/project.toml
~~~

In Conductor choose **Build > Build Desktop Experience**. Wait for a successful package result, then run the desktop application inside:

~~~text
examples/idtx-conductor/build/desktop/Conductor Desktop Multiplayer/
~~~

On Windows the entry is **idtx-runtime.exe**. Keep the entire finished application directory, including run.toml, levels, behavior modules and native libraries. Conductor packages the compatible supplied Runtime; the Build menu does not compile a new native Runtime itself. A source checkout may need the normal Studio bundle setup to supply those native resources; see [desktop delivery](../../docs/handbook/src/delivery/cooking.md).

Use the **complete cooked project** for this walkthrough: its manifest registers login, lobby and workspace. Current-stage **Preview in Desktop** is useful for inspecting an individual screen but does not supply the full project travel registry. Launching an individual USDA with --stage also omits the project player and transition setup.

The package selects desktop mode. It requires no OpenXR runtime, controller bindings, headset or XR setup. Localhost addresses the machine running each client; both demonstration clients should run on the machine hosting Core. To use another machine, change CORE and LOGIN_URL in [support.rs](behaviors/support.rs), and the corresponding exact origin and host policy in [project.toml](project.toml), then rebuild. Update the reference-policy assertions in [the validation helper](tools/src/main.rs) to match the new origin too.

## Use the lobby

Move the mouse to aim the desktop view at the panel; click with the left mouse button. WASD moves the player. The pointer marks the widget under the center of the view.

On the login screen, choose **Edit username** or **Edit password**, then click the visible keyboard keys. **Letters / CAPITALS / symbols** changes its page; **Backspace** and **Clear field** edit the selected field. The keyboard covers printable ASCII, including punctuation and space. It uses ordinary widget fields and a panel-background click handler, so it needs no platform text-entry integration. Passwords display only asterisks. No account name or password is preconfigured.

Choose **Sign in**. Core receives POST /api/v1/auth/login with the entered username and password. A successful response places its bearer token into the host's exact-origin credential store and travels to the lobby. Failed or cancelled requests stay on the login screen. Cancelling a pending request prevents its eventual response from restoring credentials.

| Control | Core operations and result |
|---|---|
| **Create NEW stage + session** | Creates an empty stage named “Conductor desktop multiplayer world”, then creates a separate persistent collaborative_runtime session for its returned stage ID. |
| **Start session 1–4** | Creates a new runtime session for the exact stage beside that button. The catalog lists authorized stages that Core marks eligible for embedded collaboration. |
| **Join session 1–4** | Validates the exact selected existing runtime session, then travels to it. It does not create another session. |
| **Refresh catalogs / Previous / Next** | Fetches bounded pages from Core. Listings are not hardcoded project data. |
| **Sign out** | Clears runtime credentials and returns to Login. |

An empty row does nothing. While an operation is pending, additional creation/join clicks are ignored. A failed or uncertain creation does not retry automatically: refresh before retrying, because the stage or session may already exist. Stage creation and session creation are separate operations; if the second fails, the new stage remains discoverable.

## How the behaviors implement the flow

~~~mermaid
sequenceDiagram
    participant L as Login behavior
    participant H as Native host
    participant C as IDTX Core
    participant B as Lobby behavior
    participant W as Workspace behavior
    L->>H: asynchronous login HTTP request
    H->>C: POST /api/v1/auth/login
    C-->>L: login response through host callback
    L->>H: store token for the exact Core origin
    L->>B: level.goto("lobby")
    B->>H: list/create stage and session tickets
    H->>C: authenticated catalog/session operations
    C-->>B: non-secret results through host tickets
    B->>H: validate selected session; carry its ID
    B->>W: level.goto("workspace")
    W->>H: join selected session at empty Shared holder
    H->>C: admit membership; connect and synchronize
    H-->>W: ready after snapshot application and composition
    W->>H: activate presence using local desktop camera
    H->>C: bounded transient participant head poses
    W->>H: leave
    H->>C: release this membership
    W->>B: level.goto("lobby")
~~~

The relevant implementation points are documented beside the actual calls:

| File | What to study |
|---|---|
| [login.rs](behaviors/login.rs) | Transient credential input, masked display, asynchronous HTTP completion, cancellation/auth generation guard, exact-origin token storage. |
| [lobby.rs](behaviors/lobby.rs) | Bounded catalog pages, one admitted request at a time, explicit runtime mode and persistence, separate creation operations, validation before travel. |
| [workspace.rs](behaviors/workspace.rs) | Destination-owned join, readiness polling, presence, shared primitive creation and follow-up edits, optional peer visuals, reconnect, leave-before-logout ordering. |
| [support.rs](behaviors/support.rs) | Bounded response contracts, printable keyboard mapping and correct JSON escaping. |
| [pointer.rs](behaviors/pointer.rs) | Local camera ray, widget hit testing and click routing. |
| [project.toml](project.toml) | Level registry, desktop target, required remote support and explicit loopback/credential policy. |
| [workspace.usda](levels/workspace.usda) | Empty fixed Shared holder beside a local menu; there is no authored remote payload or saved session. |

The multiplayer facade queues typed host work. A returned ticket only means admission. The behavior polls once per update; success for **join** means the initial authoritative content has been applied and composed. Native SDK stubs return Unsupported, so a native source test cannot silently simulate a successful server connection.

Only the non-secret session ID crosses the level transition. The configured Core origin is a constant in this example. The destination creates its own membership after travel, avoiding a socket owned by a behavior that has just been destroyed. The runtime's level transition places the local player at the destination Spawn prim. The player, camera, room floor, widgets and behaviors remain in the local workspace.

Core's current presence wire carries **head** and optional hand poses. This desktop example binds /World/Player/Head/Camera, so its synchronized pose includes player translation, yaw and camera pitch. This is a desktop camera/head contract, not a replicated player-root or full-body rig. Presence starts only after join is ready. Lobby movement, browsing and login produce no pose traffic. Remote presence is transient and does not author player prims into the shared stage.

An empty stage starts with an empty collaboration root. After connecting, choose **Place shared cube** to create an object to the right of the menu. The call uses the unified scene-edit facade with the Shared holder as its parent. The host routes that target to Core, obtains the canonical result and waits for local projection before returning a usable handle. **Raise last cube** then edits that ready handle through the same facade. Each accepted click raises it by 0.25 metres; both clients and later joiners see the accepted content. This also demonstrates why request admission is not spawn readiness.

The floor visible in this example is explicitly local. The authored Shared holder has an identity transform and should remain fixed. Its live replica is installed by the host and is absent from project files and cooked source assets. A disconnected or unauthorized target never creates a local substitute cube. The panel displays the host's failure reason when a request fails.

**Toggle peer visuals** hides or shows the trusted local spheres that present other participants; it does not stop your own pose publication. **Reconnect** requests a fresh authoritative replica of the selected session, retires the old last-cube handle, then reactivates presence. It never replays an edit whose outcome is unknown. The optional visual preference returns to the host default after a new join.

The example requests persistent workspace sessions with automatic source publication disabled. **Leave** releases only this client's membership and removes its local mount. It does not end the session, delete shared content, publish to the source stage, or sign another client out. **Leave and sign out** performs leave first while credentials still authorize it, then clears credentials and returns to Login.

## Try two desktop clients

Launch the finished application twice. For an initial check, use the **same existing Core account** in both processes: Core gives them distinct memberships, so they are separate participants even though the account is the same.

1. In A, sign in and choose **Create NEW stage + session**. Wait for the workspace's connected status.
2. In B, sign in, refresh the session list, and join A's session. Check the selected session ID in both workspace panels.
3. Move A and B independently. Confirm the remote-participant count becomes one, the local sphere used to present the peer follows the other client's camera/head pose, and the local camera remains independently controlled.
4. In A, choose **Place shared cube**, wait for Ready, then **Raise last cube**. Both clients should see the same cube and accepted movement. Toggle A's peer visuals: B should still see A, and A's participant count remains populated.
5. Leave in A. B should remain in the session; A's participant should disappear. A can refresh and join the same persistent session again; the cube remains visible.
6. Sign out in A. A returns to Login and must authenticate again. B remains signed in. Also exercise **Reconnect** and confirm it obtains a fresh snapshot before presence resumes.
7. Repeat using an eligible existing stage: start a new session from it, then join that exact session in the other client. Two sessions over one stage are distinct collaboration domains.

For **different accounts**, Core's stage ACL must grant each authenticated principal access. Core's catalog is permission-filtered; a stage is not implicitly shared with every account. An administrator can create a stage with explicit ACL entries for the intended principal IDs and then use **Start session** in this lobby. An ACL entry for an editing participant needs read, edit, presence_read and presence_publish; manage is a separate permission. Use Core's documented stage-creation API and actual principal IDs. The sample does not invent a wildcard ACL or grant access to unrelated users.

## Validate source and assets

From idtx-studio:

~~~powershell
cargo test --manifest-path examples/idtx-conductor/tools/Cargo.toml
cargo run --manifest-path examples/idtx-conductor/tools/Cargo.toml -- check
cargo run --manifest-path examples/idtx-conductor/tools/Cargo.toml -- compile
~~~

The helper checks the actual project manifest/input map and compiles the four authored behaviors. Its source tests exercise credential escaping, keyboard bounds/coverage and catalog row selection. Generated compile artifacts go into the ignored build/behaviors directory; Conductor compiles and stamps its own preview/package modules.

With native OpenUSD configured:

~~~powershell
cargo run --manifest-path examples/idtx-conductor/tools/Cargo.toml --features usd -- usd
~~~

This opens all three composed levels and checks their schemas and required prims. These checks do not prove authentication, desktop input, runtime travel or a two-client connection. Run the two-client sequence against the actual packaged application for those checks. Do not put a test password or token into project files or commit generated runtime credentials.

## Troubleshooting

| Symptom | Check |
|---|---|
| Login remains on the first screen | Core is reachable at http://localhost:8080; credentials are valid; the Runtime has remote support and the cooked network policy. |
| Catalog is empty | The account's stage/session ACLs, stage eligibility and embedded/runtime feature compatibility. An empty catalog is a valid response. |
| Login succeeds but travel fails | Run the complete cooked package with all three registered levels, not a bare stage or single-level preview. |
| Join fails after a session was listed | Refresh; sessions, permissions and compatibility can change between browsing and joining. |
| Workspace is empty | A newly created stage has no shared scene objects yet. Choose Place shared cube after joining; the local menu and floor do not become shared content. |
| Place or Raise fails | Check the panel's Core diagnostic and the participant's edit permission. Read/presence rights alone do not grant shared scene editing. |
| Behavior import is missing | Rebuild Conductor, SDK and Runtime together; old runtimes do not implement the multiplayer imports. |
