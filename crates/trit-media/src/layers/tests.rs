//! `tests` for `layers.rs`, split out in round 106: same tests,
//! same module path, the production file stays readable.

use super::*;
use crate::effects::{CropRect, EffectKind};

fn solid(width: u32, height: u32, color: [u8; 4]) -> RgbaImage {
    RgbaImage::filled(width, height, color).unwrap()
}

#[test]
fn single_layer_bake_is_pixel_identical() {
    let source = RgbaImage::new(
        3,
        2,
        vec![
            255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 0, 255, 128, 64, 32, 255, 10,
            20, 30, 255,
        ],
    )
    .unwrap();
    let doc = CompositeDocument::single("base", source.clone());
    assert_eq!(doc.canvas_size(), Some((3, 2)));
    assert_eq!(doc.bake().unwrap(), source);
}

#[test]
fn blend_modes_match_reference_formulas() {
    let backdrop = [0.5, 0.25, 0.8];
    let source = [0.4, 0.75, 0.5];
    let close = |a: [f32; 3], b: [f32; 3]| a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1.0e-6);
    assert!(close(BlendMode::Normal.blend(backdrop, source), source));
    assert!(close(
        BlendMode::Multiply.blend(backdrop, source),
        [0.2, 0.1875, 0.4]
    ));
    assert!(close(
        BlendMode::Screen.blend(backdrop, source),
        [0.7, 0.8125, 0.9]
    ));
    assert!(close(
        BlendMode::Overlay.blend([0.4, 0.6, 0.5], [0.5, 0.5, 0.5]),
        [0.4, 0.6, 0.5]
    ));
    assert!(close(
        BlendMode::Darken.blend(backdrop, source),
        [0.4, 0.25, 0.5]
    ));
    assert!(close(
        BlendMode::Lighten.blend(backdrop, source),
        [0.5, 0.75, 0.8]
    ));
    assert!(close(
        BlendMode::Add.blend(backdrop, source),
        [0.9, 1.0, 1.0]
    ));
}

#[test]
fn multi_layer_order_opacity_blend_and_visibility() {
    let base = solid(4, 4, [100, 80, 60, 255]);
    let top = solid(4, 4, [220, 200, 180, 255]);
    let mut doc = CompositeDocument::single("base", base.clone());
    doc.add_layer("top", top.clone()).unwrap();
    let normal = doc.bake().unwrap();
    assert_eq!(normal.pixel(0, 0), [220, 200, 180, 255]);
    doc.layers[1].opacity = 0.5;
    let half = doc.bake().unwrap();
    let p = half.pixel(1, 1);
    assert!((i32::from(p[0]) - 160).abs() <= 2, "p={p:?}");
    assert!((i32::from(p[1]) - 140).abs() <= 2, "p={p:?}");
    assert!((i32::from(p[2]) - 120).abs() <= 2, "p={p:?}");
    doc.layers[1].opacity = 1.0;
    doc.layers[1].blend = BlendMode::Multiply;
    let mult = doc.bake().unwrap().pixel(0, 0);
    assert!((i32::from(mult[0]) - 86).abs() <= 2, "mult={mult:?}");
    doc.layers[1].blend = BlendMode::Screen;
    let screen = doc.bake().unwrap().pixel(0, 0);
    assert!(screen[0] > 220 && screen[0] < 240, "screen={screen:?}");
    doc.layers[1].visible = false;
    assert_eq!(doc.bake().unwrap(), base);
    doc.layers[1].visible = true;
    doc.layers[1].blend = BlendMode::Normal;
    doc.move_layer(1, 0).unwrap();
    assert_eq!(doc.bake().unwrap().pixel(0, 0), base.pixel(0, 0));
}

#[test]
fn layers_use_their_own_crop_effects_and_limits() {
    let base = solid(8, 8, [10, 20, 30, 255]);
    let mut doc = CompositeDocument::single("base", base);
    doc.layers[0].edits.crop = CropRect {
        x: 0.5,
        y: 0.5,
        width: 0.5,
        height: 0.5,
    };
    assert_eq!(doc.canvas_size(), Some((4, 4)));
    let top = solid(4, 4, [200, 100, 50, 255]);
    let index = doc.add_layer("top", top).unwrap();
    doc.layers[index]
        .edits
        .add_effect(EffectKind::Brightness { amount: -0.5 })
        .unwrap();
    let baked = doc.bake().unwrap();
    assert_eq!((baked.width, baked.height), (4, 4));
    let p = baked.pixel(0, 0);
    assert!(p[0] > 60 && p[0] < 95, "brightness effect applied: {p:?}");
    while doc.layers.len() < CompositeDocument::MAX_LAYERS {
        doc.add_layer("extra", solid(2, 2, [1, 2, 3, 255])).unwrap();
    }
    assert!(matches!(
        doc.add_layer("overflow", solid(2, 2, [1, 2, 3, 255])),
        Err(MediaError::InvalidEdit(_))
    ));
    let mut single = CompositeDocument::single("only", solid(2, 2, [1, 2, 3, 255]));
    assert!(matches!(
        single.remove_layer(0),
        Err(MediaError::InvalidEdit(_))
    ));
}

#[test]
fn placement_contain_scale_and_offsets() {
    let base = solid(8, 8, [0, 0, 0, 255]);
    let top = solid(2, 2, [255, 255, 255, 255]);
    let mut doc = CompositeDocument::single("base", base);
    doc.add_layer("top", top).unwrap();
    assert_eq!(doc.bake().unwrap().pixel(0, 0), [255, 255, 255, 255]);
    doc.layers[1].placement.scale = 0.5;
    let baked = doc.bake().unwrap();
    assert_eq!(baked.pixel(4, 4), [255, 255, 255, 255]);
    assert_eq!(baked.pixel(0, 0), [0, 0, 0, 255]);
    doc.layers[1].placement.offset_x = 0.4;
    let baked = doc.bake().unwrap();
    assert_eq!(baked.pixel(0, 4), [0, 0, 0, 255]);
    assert_eq!(baked.pixel(7, 4), [255, 255, 255, 255]);
    doc.layers[1].placement = LayerPlacement {
        fit: LayerFit::Stretch,
        ..LayerPlacement::default()
    };
    assert_eq!(doc.bake().unwrap().pixel(0, 0), [255, 255, 255, 255]);
}

#[test]
fn linear_and_radial_masks_with_invert() {
    let base = solid(16, 16, [0, 0, 0, 255]);
    let top = solid(16, 16, [255, 255, 255, 255]);
    let mut doc = CompositeDocument::single("base", base);
    doc.add_layer("top", top).unwrap();
    doc.layers[1].mask.kind = MaskKind::Linear {
        angle_deg: 0.0,
        start: 0.1,
        end: 0.9,
    };
    let baked = doc.bake().unwrap();
    assert!(
        baked.pixel(0, 8)[0] < 30,
        "left hidden: {:?}",
        baked.pixel(0, 8)
    );
    assert!(
        baked.pixel(15, 8)[0] > 225,
        "right visible: {:?}",
        baked.pixel(15, 8)
    );
    let mid = baked.pixel(8, 8)[0];
    assert!(mid > 50 && mid < 220, "middle blended: {mid}");
    doc.layers[1].mask.invert = true;
    let inverted = doc.bake().unwrap();
    assert!(inverted.pixel(0, 8)[0] > 225);
    assert!(inverted.pixel(15, 8)[0] < 30);
    doc.layers[1].mask = LayerMask {
        kind: MaskKind::Radial {
            center_x: 0.5,
            center_y: 0.5,
            radius_x: 0.3,
            radius_y: 0.3,
            feather: 0.2,
        },
        invert: false,
    };
    let radial = doc.bake().unwrap();
    assert_eq!(radial.pixel(8, 8), [255, 255, 255, 255]);
    assert_eq!(radial.pixel(0, 0), [0, 0, 0, 255]);
    assert_eq!(LayerMask::none().factor_at(0.2, 0.2), 1.0);
    let hard = LayerMask {
        kind: MaskKind::Radial {
            center_x: 0.5,
            center_y: 0.5,
            radius_x: 0.25,
            radius_y: 0.25,
            feather: 0.0,
        },
        invert: false,
    };
    assert_eq!(hard.factor_at(0.5, 0.5), 1.0);
    assert_eq!(hard.factor_at(0.0, 0.0), 0.0);
    assert!((0.0..=1.0).contains(&hard.factor_at(0.3, 0.3)));
    let bad = MaskKind::Radial {
        center_x: f32::NAN,
        center_y: 4.0,
        radius_x: -1.0,
        radius_y: 99.0,
        feather: 9.0,
    }
    .clamped();
    assert_eq!(
        bad,
        MaskKind::Radial {
            center_x: 0.5,
            center_y: 1.0,
            radius_x: 0.05,
            radius_y: 2.0,
            feather: 1.0,
        }
    );
}

#[test]
fn brush_mask_paints_and_erases_strokes() {
    let base = solid(32, 32, [0, 0, 0, 255]);
    let top = solid(32, 32, [255, 255, 255, 255]);
    let mut doc = CompositeDocument::single("base", base);
    doc.add_layer("top", top).unwrap();
    doc.layers[1].mask = LayerMask {
        kind: MaskKind::Brush {
            strokes: vec![MaskStroke {
                points: vec![[0.25, 0.5], [0.75, 0.5]],
                radius: 0.12,
                softness: 0.0,
                erase: false,
            }],
        },
        invert: false,
    };
    let baked = doc.bake().unwrap();
    assert_eq!(baked.pixel(16, 16), [255, 255, 255, 255]);
    assert_eq!(baked.pixel(16, 2), [0, 0, 0, 255]);
    if let MaskKind::Brush { strokes } = &mut doc.layers[1].mask.kind {
        strokes.push(MaskStroke {
            points: vec![[0.5, 0.5]],
            radius: 0.1,
            softness: 0.0,
            erase: true,
        });
    }
    let erased = doc.bake().unwrap();
    assert_eq!(erased.pixel(16, 16), [0, 0, 0, 255]);
    assert_eq!(erased.pixel(7, 16), [255, 255, 255, 255]);
    doc.layers[1].mask.invert = true;
    let inverted = doc.bake().unwrap();
    assert_eq!(inverted.pixel(16, 16), [255, 255, 255, 255]);
    assert_eq!(inverted.pixel(16, 2), [255, 255, 255, 255]);
    let huge = MaskKind::Brush {
        strokes: (0..100)
            .map(|i| MaskStroke {
                points: (0..400)
                    .map(|p| [i as f32 / 100.0, p as f32 / 400.0])
                    .collect(),
                radius: 99.0,
                softness: -5.0,
                erase: false,
            })
            .collect(),
    }
    .clamped();
    if let MaskKind::Brush { strokes } = huge {
        assert_eq!(strokes.len(), MAX_BRUSH_STROKES);
        assert!(strokes.iter().all(|s| s.points.len() <= MAX_MASK_POINTS));
        assert_eq!(strokes[0].radius, 0.5);
        assert_eq!(strokes[0].softness, 0.0);
    } else {
        panic!("expected brush");
    }
}

#[test]
fn lasso_mask_fills_polygon_with_feather_and_invert() {
    let base = solid(32, 32, [0, 0, 0, 255]);
    let top = solid(32, 32, [255, 255, 255, 255]);
    let mut doc = CompositeDocument::single("base", base);
    doc.add_layer("top", top).unwrap();
    let square = vec![[0.25, 0.25], [0.75, 0.25], [0.75, 0.75], [0.25, 0.75]];
    doc.layers[1].mask = LayerMask {
        kind: MaskKind::Lasso {
            points: square.clone(),
            feather: 0.0,
        },
        invert: false,
    };
    let baked = doc.bake().unwrap();
    assert_eq!(baked.pixel(16, 16), [255, 255, 255, 255]);
    assert_eq!(baked.pixel(2, 2), [0, 0, 0, 255]);
    doc.layers[1].mask.kind = MaskKind::Lasso {
        points: square.clone(),
        feather: 0.25,
    };
    let soft = doc.bake().unwrap();
    assert!(
        soft.pixel(16, 16)[0] > 235,
        "soft centre: {:?}",
        soft.pixel(16, 16)
    );
    assert_eq!(soft.pixel(0, 0), [0, 0, 0, 255]);
    let edge = soft.pixel(8, 16)[0];
    assert!(edge > 10 && edge < 245, "feathered edge={edge}");
    doc.layers[1].mask.invert = true;
    let inverted = doc.bake().unwrap();
    assert!(
        inverted.pixel(16, 16)[0] < 20,
        "inverted centre: {:?}",
        inverted.pixel(16, 16)
    );
    assert_eq!(inverted.pixel(1, 1), [255, 255, 255, 255]);
    doc.layers[1].mask = LayerMask {
        kind: MaskKind::Lasso {
            points: vec![[0.1, 0.1], [0.2, 0.2]],
            feather: 0.1,
        },
        invert: false,
    };
    assert_eq!(doc.bake().unwrap(), solid(32, 32, [0, 0, 0, 255]));
    assert!(doc.layers[1].mask.needs_raster());
}

#[test]
fn groups_composite_in_isolation_and_keep_cache_hits() {
    let base = solid(8, 8, [200, 100, 50, 255]);
    let top = solid(8, 8, [128, 128, 128, 255]);
    let mut doc = CompositeDocument::single("base", base);
    doc.add_layer("top", top).unwrap();
    let group = doc.add_group("G").unwrap();
    doc.assign_layer_to_group(1, Some(group)).unwrap();
    doc.groups[group].opacity = 0.5;
    let mixed = doc.bake().unwrap().pixel(0, 0);
    assert!((i32::from(mixed[0]) - 164).abs() <= 2, "mixed={mixed:?}");
    assert!((i32::from(mixed[2]) - 89).abs() <= 2, "mixed={mixed:?}");
    doc.groups[group].opacity = 1.0;
    doc.groups[group].blend = BlendMode::Multiply;
    let multiplied = doc.bake().unwrap().pixel(0, 0);
    assert!(
        (i32::from(multiplied[0]) - 100).abs() <= 3,
        "group multiply={multiplied:?}"
    );
    assert!(multiplied[2] < 35, "group multiply={multiplied:?}");
    doc.groups[group].visible = false;
    assert_eq!(doc.bake().unwrap(), solid(8, 8, [200, 100, 50, 255]));
    doc.groups[group].visible = true;
    doc.groups[group].blend = BlendMode::Normal;
    doc.groups[group].mask = LayerMask {
        kind: MaskKind::Linear {
            angle_deg: 0.0,
            start: 0.1,
            end: 0.2,
        },
        invert: false,
    };
    let masked = doc.bake().unwrap();
    assert_eq!(masked.pixel(0, 0)[0], 200, "group mask hides left");
    assert_eq!(masked.pixel(7, 0)[0], 128, "group mask shows right");
    let mut cache = CompositeCache::new();
    doc.groups[group].mask = LayerMask::none();
    doc.bake_with_cache(&mut cache).unwrap();
    let first = cache.stats();
    assert_eq!(first.edited_misses, 2);
    assert_eq!(first.group_misses, 1);
    doc.bake_with_cache(&mut cache).unwrap();
    let second = cache.stats();
    assert_eq!(
        second.edited_hits, 1,
        "base layer only; group composite is cached"
    );
    assert_eq!(second.group_hits, 1);
    doc.groups[group].opacity = 0.4;
    doc.bake_with_cache(&mut cache).unwrap();
    assert_eq!(cache.stats().group_hits, 2);
    doc.layers[1].opacity = 0.5;
    doc.bake_with_cache(&mut cache).unwrap();
    assert_eq!(cache.stats().group_misses, 2);
    doc.remove_group(group).unwrap();
    assert_eq!(doc.layers[1].group, None);
    assert_eq!(doc.groups.len(), 0);
    // After ungrouping the brush/lasso raster cache hits on repeat bakes.
    doc.layers[1].mask.kind = MaskKind::Brush {
        strokes: vec![MaskStroke {
            points: vec![[0.5, 0.5]],
            radius: 0.2,
            softness: 0.5,
            erase: false,
        }],
    };
    doc.bake_with_cache(&mut cache).unwrap();
    doc.bake_with_cache(&mut cache).unwrap();
    assert!(cache.stats().mask_hits >= 1);
    assert!(matches!(
        doc.assign_layer_to_group(1, Some(0)),
        Err(MediaError::InvalidEdit(_))
    ));
}

#[test]
fn cache_reuses_unchanged_layers_after_editing_one() {
    let base = solid(8, 8, [10, 20, 30, 255]);
    let top = solid(8, 8, [40, 50, 60, 255]);
    let mut doc = CompositeDocument::single("base", base);
    doc.add_layer("top", top).unwrap();
    let mut cache = CompositeCache::new();
    doc.bake_with_cache(&mut cache).unwrap();
    assert_eq!(cache.stats().edited_misses, 2);
    doc.bake_with_cache(&mut cache).unwrap();
    assert_eq!(cache.stats().edited_hits, 2);
    assert_eq!(cache.edited_len(), 2);
    doc.layers[1]
        .edits
        .add_effect(EffectKind::Grain { amount: 0.1 })
        .unwrap();
    doc.bake_with_cache(&mut cache).unwrap();
    assert_eq!(cache.stats().edited_hits, 3);
    assert_eq!(cache.stats().edited_misses, 3);
    cache.clear();
    assert_eq!(cache.stats(), CacheStats::default());
    assert_eq!(cache.edited_len(), 0);
}
