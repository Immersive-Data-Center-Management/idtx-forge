//! Regression: a guest `set_widget_value` (→ `SessionEditOp::SetWidgetValue`)
//! authors `idtx:widget:value` on a widget-field child into the session layer,
//! and the resulting `idtx:widget:` change drives the widget re-hydrate so the
//! panel re-rasterizes — the same render path the `openExec` compute binding uses,
//! but driven by a behavior.
//!
//! This is the host half of the `widget_fetch_value` example: it exercises the
//! real `apply_session_edits` → `author_session_property` (string) → `tick()` →
//! `widget_changed` → `hydrate_widgets` chain without a wasm host, via the
//! `apply_guest_widget_value_edit_for_test` seam.
//!
//! `#[ignore]` because it links the `OpenUSD` monolith and spins up a headless
//! wgpu device. Run with the USD env configured:
//!
//! ```bash
//! IDTX_USD_DIR=… DYLD_LIBRARY_PATH=$IDTX_USD_DIR/lib \
//!   cargo test -p idtx-studio-session --features authoring -- --ignored behavior_widget
//! ```

#![cfg(feature = "authoring")]

use std::path::PathBuf;

use idtx_studio_session::{RenderWorldUnitScale, StudioSession, TextureDecodeConfig};

#[path = "../../../tests/support/mod.rs"]
mod support;

fn fixture(name: &str) -> PathBuf {
    support::usd_fixture(name)
}

/// Surfaceless wgpu device/queue for headless rendering.
fn headless_device() -> (wgpu::Device, wgpu::Queue) {
    pollster::block_on(async {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                compatible_surface: None,
                force_fallback_adapter: false,
            })
            .await
            .expect("a headless wgpu adapter");
        adapter
            .request_device(&wgpu::DeviceDescriptor {
                label: Some("idtx-behavior-widget-test"),
                required_features: wgpu::Features::empty(),
                required_limits: wgpu::Limits::default(),
                memory_hints: wgpu::MemoryHints::default(),
                trace: wgpu::Trace::Off,
                experimental_features: wgpu::ExperimentalFeatures::default(),
            })
            .await
            .expect("a headless wgpu device")
    })
}

const PANEL: &str = "/World/Readout";
const FIELD: &str = "/World/Readout/Row/Value";

#[test]
#[ignore = "requires OpenUSD link + headless GPU"]
fn distributable_login_panel_opens_and_projects_only_masked_password_text() {
    idtx_usd_extension::install().unwrap();
    let scratch = support::scratch_dir("login-panel");
    let path = scratch.path().join("login-panel.usda");
    std::fs::copy(fixture("widgets/auth_login.usda"), &path).unwrap();
    let (device, queue) = headless_device();
    let mut session = StudioSession::open_with_gpu(path, device, queue, [64, 64], TextureDecodeConfig::default(), RenderWorldUnitScale::METRE).unwrap();
    assert_eq!(session.widget_value_for_test("/Login/PasswordValue").as_deref(), Some(""));
    session.apply_guest_widget_value_edit_for_test("/Login", "PasswordValue", "***");
    session.render_one_frame(false);
    assert_eq!(session.widget_value_for_test("/Login/PasswordValue").as_deref(), Some("***"));
}

#[test]
#[ignore = "requires OpenUSD link + headless GPU"]
fn guest_set_widget_value_authors_into_the_session_layer() {
    // Register the IDTX schemas so IdtxWidgetPanel / IdtxWidgetFieldString and
    // the IdtxBehaviorAPI resolve.
    idtx_usd_extension::install().expect("register IDTX USD schema plugin");

    let (device, queue) = headless_device();
    let mut session = StudioSession::open_with_gpu(
        fixture("widgets/widget_fetch_value.usda"),
        device,
        queue,
        [256, 64],
        TextureDecodeConfig::FULL_RESOLUTION,
        RenderWorldUnitScale::METRE,
    )
    .expect("open widget fetch-value fixture");

    // The authored default is empty.
    assert_eq!(
        session.widget_value_for_test(FIELD).as_deref(),
        Some(""),
        "the IdtxWidgetFieldString starts at its authored default"
    );

    // Exactly what the `widget_fetch_value` behavior posts from `on_fetch` after
    // extracting the scalar with `aas::value_from_aas_json`: the child is
    // addressed panel-relative by name, the value is authored verbatim.
    session.apply_guest_widget_value_edit_for_test(PANEL, "Row/Value", "42.0");

    assert_eq!(
        session.widget_value_for_test(FIELD).as_deref(),
        Some("42.0"),
        "SetWidgetValue must author idtx:widget:value into the session layer on \
         the panel-relative child"
    );

    // A second author overwrites the value (behaviors poll on an interval).
    session.apply_guest_widget_value_edit_for_test(PANEL, "Row/Value", "17.5");
    assert_eq!(
        session.widget_value_for_test(FIELD).as_deref(),
        Some("17.5"),
        "re-authoring replaces the session-layer opinion"
    );
}

#[test]
#[ignore = "requires OpenUSD link + headless GPU"]
fn guest_widget_image_updates_the_live_panel_without_dirtying_source() {
    use idtx_scene::{PrimNode, WidgetElementKind, WidgetPanelComp};
    idtx_usd_extension::install().unwrap();
    let scratch = support::scratch_dir("behavior-widget-image");
    let image_path = scratch.path().join("thumbnail.png");
    image::RgbaImage::from_pixel(2, 2, image::Rgba([220, 30, 20, 255])).save(&image_path).unwrap();
    let image_path = image_path.to_string_lossy().replace('\\', "/");
    let encoded: String = image_path.bytes().map(|byte| format!("\\{byte:02x}")).collect();
    let wasm = wat::parse_str(format!(r#"(module
        (import "idtx" "idtx_session_set_widget_image" (func $image (param i64 i32 i32 i32 i32) (result i32)))
        (memory (export "memory") 1)
        (data (i32.const 0) "Image")
        (data (i32.const 16) "{encoded}")
        (data (i32.const 8192) "../Shared/Image")
        (func (export "_idtx_abi_version") (result i32) i32.const 3)
        (func (export "_idtx_on_start")
            (if (i32.ne (call $image (i64.const 0) (i32.const 8192) (i32.const 15) (i32.const 16) (i32.const {length})) (i32.const 6)) (then unreachable))
            (if (call $image (i64.const 0) (i32.const 0) (i32.const 5) (i32.const 16) (i32.const {length})) (then unreachable))))"#,
        length = image_path.len())).unwrap();
    assert!(!idtx_behavior::verify_link(&wasm, idtx_behavior::Capabilities::default()).unwrap().links);
    assert!(idtx_behavior::verify_link(&wasm, idtx_behavior::Capabilities::from_tokens(["stage_edit"])).unwrap().links);
    std::fs::write(scratch.path().join("image.wasm"), wasm).unwrap();
    let stage = scratch.path().join("image.usda");
    std::fs::write(&stage, r#"#usda 1.0
(defaultPrim = "Panel"
 metersPerUnit = 1
 upAxis = "Y")
def IdtxWidgetPanel "Panel" (prepend apiSchemas = ["IdtxBehaviorAPI"])
{
    float2 idtx:widget:size = (1, 1)
    int2 idtx:widget:resolution = (32, 32)
    token idtx:behavior:kind = "runtime"
    string idtx:behavior:name = "widget-image-test"
    string idtx:behavior:uuid = "widget-image-test"
    string idtx:behavior:version = "1"
    asset idtx:behavior:module = @image.wasm@
    uniform token[] idtx:behavior:capabilities = ["stage_edit"]
    def IdtxWidgetImage "Image"
    {
        asset idtx:widget:image = @@
    }
}
"#).unwrap();
    let original = std::fs::read_to_string(&stage).unwrap();
    let (device, queue) = headless_device();
    let mut session = StudioSession::open_with_gpu(&stage, device, queue, [32,32],
        TextureDecodeConfig::FULL_RESOLUTION, RenderWorldUnitScale::METRE).unwrap();
    let root = session.root_layer_snapshot().unwrap();
    assert_eq!(session.attach_authored_behaviors(|_| None), 1);
    session.set_play_state(idtx_behavior::PlayState::Playing);
    for _ in 0..3 { session.tick_behaviors(0.01); }
    let panel = session.world().iter_entities().find_map(|entity| {
        (entity.get::<PrimNode>()?.path == "/Panel").then(|| entity.get::<WidgetPanelComp>()).flatten()
    }).unwrap();
    let image = panel.elements.iter().find(|element| element.kind == WidgetElementKind::Image).unwrap();
    assert_eq!(image.image_path.as_deref(), Some(image_path.as_str()));
    session.render_one_frame(false);
    assert_eq!(session.root_layer_snapshot().unwrap(), root);
    assert_eq!(std::fs::read_to_string(stage).unwrap(), original);
}
