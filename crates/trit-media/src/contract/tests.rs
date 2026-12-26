//! `tests` for `contract.rs`, split into its own file: same tests,
//! same module path, the production file stays readable.

use super::*;
use crate::effects::{CropRect, EffectKind};
use crate::layers::{LayerFit, MaskKind, MaskStroke};
use crate::library::ImageLibrary;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(0);

fn temp_library() -> (ImageLibrary, PathBuf) {
    let root = std::env::temp_dir().join(format!(
        "trit-media-contract-test-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("textures")).unwrap();
    crate::RgbaImage::filled(16, 16, [200, 80, 40, 255])
        .unwrap()
        .save_png(root.join("textures/base.png"))
        .unwrap();
    crate::RgbaImage::filled(8, 8, [30, 160, 220, 255])
        .unwrap()
        .save_png(root.join("textures/top.png"))
        .unwrap();
    let library = ImageLibrary::scan(&root).unwrap();
    (library, root)
}

#[test]
fn state_json_roundtrip_and_initial_document() {
    let (library, root) = temp_library();
    let doc = EditorStateDoc::initial(&library, Some("textures/base.png")).unwrap();
    assert_eq!(doc.schema, EDITOR_STATE_SCHEMA);
    assert_eq!(doc.layers.len(), 1);
    assert_eq!(doc.selected_image.as_deref(), Some("textures/base.png"));
    let json = doc.to_json().unwrap();
    assert!(json.contains("\"schema\": \"trit-media-editor 1\""));
    let parsed = EditorStateDoc::from_json(&json).unwrap();
    assert_eq!(parsed, doc);
    parsed.validate(Some(&library)).unwrap();
    // Default construction uses the current schema.
    let default = EditorStateDoc::default();
    assert_eq!(default.schema, EDITOR_STATE_SCHEMA);
    // Roundtrip through runtime composite.
    let (selected, composite, brush) = parsed.to_composite(&library).unwrap();
    assert_eq!(selected.as_deref(), Some("textures/base.png"));
    assert_eq!(composite.layers.len(), 1);
    assert_eq!(
        composite.layers[0].asset.as_deref(),
        Some("textures/base.png")
    );
    assert_eq!(brush, BrushDoc::default());
    let captured = EditorStateDoc::from_workspace(selected.as_deref(), &composite, brush);
    assert_eq!(captured, parsed);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn validation_rejects_bad_schema_assets_groups_and_ranges() {
    let (library, root) = temp_library();
    let mut doc = EditorStateDoc::initial(&library, Some("textures/base.png")).unwrap();
    doc.schema = "wrong".to_owned();
    assert!(matches!(
        doc.validate(Some(&library)),
        Err(MediaError::InvalidEdit(_))
    ));
    doc.schema = EDITOR_STATE_SCHEMA.to_owned();
    doc.layers[0].asset = "textures/missing.png".to_owned();
    assert!(matches!(
        doc.validate(Some(&library)),
        Err(MediaError::AssetNotFound(_))
    ));
    doc.layers[0].asset = "textures/base.png".to_owned();
    doc.layers[0].group = Some(0);
    assert!(matches!(
        doc.validate(Some(&library)),
        Err(MediaError::InvalidEdit(_))
    ));
    doc.layers[0].group = None;
    doc.layers[0].opacity = 2.0;
    assert!(matches!(
        doc.validate(Some(&library)),
        Err(MediaError::InvalidEdit(_))
    ));
    doc.layers[0].opacity = 1.0;
    doc.brush.radius = 9.0;
    assert!(matches!(
        doc.validate(Some(&library)),
        Err(MediaError::InvalidEdit(_))
    ));
    // Lenient clamped() fixes ranges and then validates.
    let fixed = doc.clamped();
    fixed.validate(Some(&library)).unwrap();
    let _ = fs::remove_dir_all(root);
}

#[test]
fn typed_ops_build_layers_groups_masks_effects_and_history() {
    let (library, root) = temp_library();
    let initial = EditorStateDoc::initial(&library, Some("textures/base.png")).unwrap();
    let ops_json = r#"[
        {"op":"add_layer","asset":"textures/top.png"},
        {"op":"set_layer_opacity","index":1,"opacity":0.5},
        {"op":"set_layer_blend","index":1,"blend":"multiply"},
        {"op":"set_layer_mask","index":1,"mask":{"kind":{"type":"brush","strokes":[{"points":[[0.2,0.5],[0.8,0.5]],"radius":0.12,"softness":0.2}]}}},
        {"op":"add_group","name":"FX"},
        {"op":"assign_layer_to_group","layer":1,"group":0},
        {"op":"set_group_opacity","index":0,"opacity":0.8},
        {"op":"add_effect","layer":0,"effect":{"type":"grain","amount":0.05}},
        {"op":"set_crop","layer":0,"crop":{"x":0.1,"y":0.1,"width":0.8,"height":0.8}},
        {"op":"set_brush","radius":0.2,"softness":0.6,"eraser":true},
        {"op":"undo"},
        {"op":"redo"},
        {"op":"set_layer_placement","index":1,"placement":{"scale":0.5,"offset_x":0.1,"offset_y":0.0,"fit":"contain"}}
    ]"#;
    let ops = parse_ops_json(ops_json).unwrap();
    assert_eq!(ops.len(), 13);
    let result = apply_ops_with_history(initial.clone(), &ops, &library).unwrap();
    result.validate(Some(&library)).unwrap();
    assert_eq!(result.layers.len(), 2);
    assert_eq!(result.layers[1].asset, "textures/top.png");
    assert_eq!(result.layers[1].blend, BlendMode::Multiply);
    assert!((result.layers[1].opacity - 0.5).abs() < 1e-6);
    assert!(matches!(result.layers[1].mask.kind, MaskKind::Brush { .. }));
    assert_eq!(result.layers[1].group, Some(0));
    assert_eq!(result.groups.len(), 1);
    assert!((result.groups[0].opacity - 0.8).abs() < 1e-6);
    assert_eq!(result.layers[0].edits.effects.len(), 1);
    assert_eq!(
        result.layers[0].edits.effects[0].kind,
        EffectKind::Grain { amount: 0.05 }
    );
    assert_eq!(result.layers[1].placement.fit, LayerFit::Contain);
    assert!((result.layers[1].placement.scale - 0.5).abs() < 1e-6);
    assert!(result.brush.eraser);
    assert!((result.brush.radius - 0.2).abs() < 1e-6);
    // Apply the JSON state to runtime composite and bake.
    let (_, composite, _) = result.to_composite(&library).unwrap();
    let baked = composite.bake().unwrap();
    assert_eq!((baked.width, baked.height), (13, 13));
    // A chain with undo back to single layer + preset + effect parameter.
    let ops =
        parse_ops_json(r#"{"op":"add_effect","layer":0,"effect":{"type":"contrast"}}"#).unwrap();
    let with_contrast = apply_ops_with_history(initial.clone(), &ops, &library).unwrap();
    assert_eq!(with_contrast.layers[0].edits.effects.len(), 1);
    let ops = parse_ops_json(
        r#"[{"op":"add_effect","layer":0,"effect":{"type":"contrast"}},{"op":"set_effect_param","layer":0,"effect":0,"param":0,"value":1.8},{"op":"set_effect_param","layer":0,"effect":0,"param":0,"value":9.0},{"op":"apply_preset","layer":0,"preset":"film"}]"#,
    )
    .unwrap();
    let result = apply_ops_with_history(initial.clone(), &ops, &library).unwrap();
    // Clamped param then preset replaced stack with 4 clips.
    assert_eq!(result.layers[0].edits.effects.len(), 4);
    // History is per ops sequence: four edits + four undos returns to initial.
    let undo_chain = parse_ops_json(
        r#"[{"op":"add_effect","layer":0,"effect":{"type":"contrast"}},{"op":"set_effect_param","layer":0,"effect":0,"param":0,"value":1.8},{"op":"set_effect_param","layer":0,"effect":0,"param":0,"value":9.0},{"op":"apply_preset","layer":0,"preset":"film"},{"op":"undo"},{"op":"undo"},{"op":"undo"},{"op":"undo"}]"#,
    )
    .unwrap();
    let reverted = apply_ops_with_history(initial.clone(), &undo_chain, &library).unwrap();
    assert_eq!(reverted, initial);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn invalid_ops_and_history_underflow_are_errors() {
    let (library, root) = temp_library();
    let initial = EditorStateDoc::initial(&library, Some("textures/base.png")).unwrap();
    for op in [
        r#"{"op":"select_image","asset":"textures/missing.png"}"#,
        r#"{"op":"remove_layer","index":0}"#,
        r#"{"op":"move_layer","from":0,"to":5}"#,
        r#"{"op":"set_layer_opacity","index":9,"opacity":0.5}"#,
        r#"{"op":"assign_layer_to_group","layer":0,"group":0}"#,
        r#"{"op":"apply_preset","layer":0,"preset":"nope"}"#,
        r#"{"op":"undo"}"#,
        r#"{"op":"redo"}"#,
    ] {
        let ops = parse_ops_json(op).unwrap();
        assert!(
            apply_ops_with_history(initial.clone(), &ops, &library).is_err(),
            "expected error for {op}"
        );
    }
    // Wrong param index and missing preset.
    let bad_param = parse_ops_json(
        r#"[{"op":"add_effect","layer":0,"effect":{"type":"contrast"}},{"op":"set_effect_param","layer":0,"effect":0,"param":3,"value":1.0}]"#,
    )
    .unwrap();
    assert!(apply_ops_with_history(initial.clone(), &bad_param, &library).is_err());
    // Single op object parsing also works.
    let single = parse_ops_json(r#"{"op":"set_brush","radius":0.3}"#).unwrap();
    assert_eq!(single.len(), 1);
    assert!(matches!(
        parse_ops_json("not json"),
        Err(MediaError::Json(_))
    ));
    // Lasso mask JSON roundtrip through an op.
    let lasso = parse_ops_json(
        r#"[{"op":"set_layer_mask","index":0,"mask":{"kind":{"type":"lasso","points":[[0.2,0.2],[0.8,0.2],[0.8,0.8],[0.2,0.8]],"feather":0.1},"invert":true}}]"#,
    )
    .unwrap();
    let result = apply_ops_with_history(initial.clone(), &lasso, &library).unwrap();
    assert!(matches!(result.layers[0].mask.kind, MaskKind::Lasso { .. }));
    assert!(result.layers[0].mask.invert);
    // Moved effect, crop, mask stroke helper constructors compile.
    let _ = (
        CropRect::full(),
        MaskStroke {
            points: vec![[0.5, 0.5]],
            radius: 0.1,
            softness: 0.5,
            erase: false,
        },
        LayerMask::none(),
    );
    let _ = fs::remove_dir_all(root);
}
