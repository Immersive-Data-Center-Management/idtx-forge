//! Authored button dimensions survive hydration and invalidate cached rasters.
#![cfg(feature = "usd-extension")]

use idtx_scene::widget_layout::{WidgetElementRect, compute_widget_layout};
use idtx_scene::{PopulatorRegistry, SceneHydrator, WidgetPanelComp};
use idtx_usd::StageService;

const STAGE: &str = r#"#usda 1.0
def IdtxWidgetPanel "Panel" {
    float2 idtx:widget:size = (0.8, 0.4)
    int2 idtx:widget:resolution = (200, 100)
    float idtx:widget:pixelsPerUnit = 0
    def IdtxWidgetButton "Automatic" {
        float2 idtx:widget:position = (0.1, 0.1)
    }
    def IdtxWidgetButton "Sized" {
        float2 idtx:widget:position = (0.1, 0.5)
        float2 idtx:widget:size = (0.25, 0.2)
    }
    def IdtxWidgetLabel "Text" {
        float2 idtx:widget:position = (0.8, 0.8)
        float2 idtx:widget:size = (0.01, 0.01)
        string idtx:widget:text = "Unaffected"
    }
}
"#;

fn panel(hydrator: &SceneHydrator) -> WidgetPanelComp {
    hydrator
        .world()
        .iter_entities()
        .find_map(|entity| entity.get::<WidgetPanelComp>().cloned())
        .unwrap()
}

fn element_rect(panel: &WidgetPanelComp, name: &str) -> WidgetElementRect {
    compute_widget_layout(panel.resolution, &panel.elements)
        .into_iter()
        .find(|element| panel.elements[element.index].path == name)
        .unwrap()
        .label_box
}

#[test]
fn button_size_hydrates_and_live_width_and_height_edits_invalidate_raster() {
    idtx_usd_extension::install().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("button-size.usda");
    std::fs::write(&path, STAGE).unwrap();
    let mut service = StageService::open(&path).unwrap();
    let mut hydrator = SceneHydrator::new(PopulatorRegistry::new());
    hydrator.apply_topology_delta(&service.project_topology_paths(&[]).unwrap(), &service);
    hydrator.hydrate_widgets(&service);
    let initial = panel(&hydrator);
    assert_eq!(
        initial.size,
        [0.8, 0.4],
        "panel size remains in world units"
    );
    assert_eq!(initial.resolution, [200, 100]);
    let sized = initial
        .elements
        .iter()
        .find(|element| element.path == "Sized")
        .unwrap();
    assert_eq!(sized.size, Some([0.25, 0.2]));
    assert!(
        initial
            .elements
            .iter()
            .filter(|element| element.path != "Sized")
            .all(|element| element.size.is_none()),
        "only a sized button receives explicit dimensions"
    );
    let rect = element_rect(&initial, "Sized");
    assert_eq!((rect.x0, rect.y0, rect.x1, rect.y1), (20, 50, 70, 70));
    let automatic = element_rect(&initial, "Automatic");
    assert_eq!(
        automatic.x1, 194,
        "unsized buttons retain the available panel width"
    );

    let mut previous_hash = initial.content_hash;
    for (size, expected_right, expected_bottom) in [([0.4, 0.2], 100, 70), ([0.4, 0.3], 100, 80)] {
        // Float2 has no PropertyValue variant; edit the authored layer, as the
        // source editor does, then project its existing prims and rehydrate.
        let text = STAGE.replace(
            "float2 idtx:widget:size = (0.25, 0.2)",
            &format!("float2 idtx:widget:size = ({}, {})", size[0], size[1]),
        );
        service.replace_root_layer_text(&text).unwrap();
        hydrator.apply_topology_delta(&service.project_topology_paths(&[]).unwrap(), &service);
        let authored = service.root_layer_text().unwrap();
        hydrator.hydrate_widgets(&service);
        let updated = panel(&hydrator);
        assert_ne!(
            updated.content_hash, previous_hash,
            "each dimension edit invalidates rasterization"
        );
        previous_hash = updated.content_hash;
        let rect = element_rect(&updated, "Sized");
        assert_eq!(
            (rect.x0, rect.y0, rect.x1, rect.y1),
            (20, 50, expected_right, expected_bottom)
        );
        assert_eq!(element_rect(&updated, "Automatic"), automatic);
        assert_eq!(
            service.root_layer_text().unwrap(),
            authored,
            "hydration must not rewrite the layer"
        );
    }

    for (size, expected) in [
        ("(0.25, nan)", Some([0.25, 0.0])),
        ("(inf, 0.2)", Some([0.0, 0.2])),
        ("(-1, 0)", None),
    ] {
        let text = STAGE.replace("(0.25, 0.2)", size);
        service.replace_root_layer_text(&text).unwrap();
        hydrator.apply_topology_delta(&service.project_topology_paths(&[]).unwrap(), &service);
        hydrator.hydrate_widgets(&service);
        let updated = panel(&hydrator);
        assert_eq!(
            updated
                .elements
                .iter()
                .find(|element| element.path == "Sized")
                .unwrap()
                .size,
            expected,
        );
        assert_eq!(
            hydrator.hydrate_widgets(&service),
            0,
            "invalid automatic axes must not dirty an unchanged panel",
        );
    }

    service.replace_root_layer_text(STAGE).unwrap();
    hydrator.apply_topology_delta(&service.project_topology_paths(&[]).unwrap(), &service);
    hydrator.hydrate_widgets(&service);
    assert_eq!(
        panel(&hydrator).content_hash,
        initial.content_hash,
        "restoring the authored size restores the raster key"
    );
}
