//! `tests` for `effects.rs`, split into its own file: same tests,
//! same module path, the production file stays readable.

use super::*;

fn gradient(width: u32, height: u32) -> RgbaImage {
    let mut pixels = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            pixels.extend_from_slice(&[
                (x * 255 / width.max(1)) as u8,
                (y * 255 / height.max(1)) as u8,
                128,
                255,
            ]);
        }
    }
    RgbaImage::new(width, height, pixels).expect("gradient")
}

#[test]
fn full_crop_without_effects_is_pixel_identical() {
    let source = gradient(8, 8);
    let doc = ImageDocument::new();
    let baked = doc.bake(&source).expect("bake");
    assert_eq!(baked, source);
}

#[test]
fn crop_extracts_expected_region_and_dimensions() {
    let source = gradient(8, 4);
    let doc = ImageDocument {
        crop: CropRect {
            x: 0.25,
            y: 0.5,
            width: 0.5,
            height: 0.5,
        },
        effects: Vec::new(),
    };
    let baked = doc.bake(&source).expect("bake");
    assert_eq!((baked.width, baked.height), (4, 2));
    assert_eq!(baked.pixel(0, 0), source.pixel(2, 2));
    assert_eq!(baked.pixel(3, 1), source.pixel(5, 3));
    // Crop clamps invalid values.
    let clamped = CropRect {
        x: 0.9,
        y: -2.0,
        width: 0.5,
        height: f32::NAN,
    }
    .clamped();
    assert!(clamped.x + clamped.width <= 1.0001);
    assert_eq!(clamped.y, 0.0);
    assert_eq!(clamped.height, 1.0);
    let square = CropRect::centered_aspect(1.0);
    assert!((square.width - 1.0).abs() < 1e-6);
    assert!((square.height - 1.0).abs() < 1e-6);
    let wide = CropRect::centered_aspect(16.0 / 9.0);
    assert!((wide.width - 1.0).abs() < 1e-6);
    assert!((wide.height - 9.0 / 16.0).abs() < 1e-4);
    assert!((wide.y - (1.0 - wide.height) * 0.5).abs() < 1e-6);
}

#[test]
fn brightness_contrast_saturation_and_hue_are_deterministic() {
    let source = RgbaImage::filled(2, 2, [100, 120, 140, 255]).expect("image");
    let mut doc = ImageDocument::new();
    doc.add_effect(EffectKind::Brightness { amount: 0.1 })
        .unwrap();
    let bright = doc.bake(&source).unwrap();
    assert!(bright.pixel(0, 0)[0] > 100);
    let again = doc.bake(&source).unwrap();
    assert_eq!(bright, again);

    let mut mono = ImageDocument::new();
    mono.add_effect(EffectKind::Saturation { amount: 0.0 })
        .unwrap();
    let baked = mono.bake(&source).unwrap();
    let p = baked.pixel(0, 0);
    assert_eq!(p[0], p[1]);
    assert_eq!(p[1], p[2]);

    let mut zero = ImageDocument::new();
    zero.add_effect(EffectKind::HueShift { degrees: 0.0 })
        .unwrap();
    assert_eq!(zero.bake(&source).unwrap(), source);

    let mut contrast = ImageDocument::new();
    contrast
        .add_effect(EffectKind::Contrast { amount: 2.0 })
        .unwrap();
    let baked = contrast
        .bake(&RgbaImage::filled(1, 1, [200, 200, 200, 255]).unwrap())
        .unwrap();
    assert_eq!(baked.pixel(0, 0)[0], 255);
    assert_eq!(baked.pixel(0, 0)[3], 255);
}

#[test]
fn blur_smooths_an_impulse_and_preserves_alpha() {
    let mut source = RgbaImage::filled(9, 9, [0, 0, 0, 255]).expect("image");
    let center = ((4 * 9 + 4) * 4) as usize;
    source.pixels[center] = 255;
    source.pixels[center + 1] = 255;
    source.pixels[center + 2] = 255;
    let mut doc = ImageDocument::new();
    doc.add_effect(EffectKind::Blur { radius_px: 3.0 }).unwrap();
    let baked = doc.bake(&source).unwrap();
    let c = baked.pixel(4, 4);
    assert!(c[0] < 255 && c[0] > 0, "impulse center blurred: {c:?}");
    let neighbour = baked.pixel(5, 4);
    assert!(
        neighbour[0] > 0,
        "energy spread to neighbour: {neighbour:?}"
    );
    assert!(baked.pixels.as_chunks::<4>().0.iter().all(|p| p[3] == 255));
}

#[test]
fn vignette_darkens_corners_not_centre() {
    let source = RgbaImage::filled(16, 16, [220, 220, 220, 255]).expect("image");
    let mut doc = ImageDocument::new();
    doc.add_effect(EffectKind::Vignette {
        strength: 0.8,
        radius: 0.4,
    })
    .unwrap();
    let baked = doc.bake(&source).unwrap();
    let centre = baked.pixel(8, 8);
    let corner = baked.pixel(0, 0);
    assert_eq!(centre[0], 220);
    assert!(corner[0] < centre[0] - 10, "corner={corner:?}");
}

#[test]
fn grain_is_deterministic_and_changes_pixels() {
    let source = RgbaImage::filled(12, 12, [128, 128, 128, 255]).expect("image");
    let mut doc = ImageDocument::new();
    doc.add_effect(EffectKind::Grain { amount: 0.1 }).unwrap();
    let a = doc.bake(&source).unwrap();
    let b = doc.bake(&source).unwrap();
    assert_eq!(a, b);
    assert_ne!(a, source);
    assert!(a.pixels.as_chunks::<4>().0.iter().all(|p| p[3] == 255));
}

#[test]
fn effect_stack_is_ordered_toggleable_and_reorderable() {
    let source = gradient(6, 6);
    let mut first = ImageDocument::new();
    first.add_effect(EffectKind::Grain { amount: 0.2 }).unwrap();
    first
        .add_effect(EffectKind::Blur { radius_px: 3.0 })
        .unwrap();
    let mut second = ImageDocument::new();
    second
        .add_effect(EffectKind::Blur { radius_px: 3.0 })
        .unwrap();
    second
        .add_effect(EffectKind::Grain { amount: 0.2 })
        .unwrap();
    assert_ne!(first.bake(&source).unwrap(), second.bake(&source).unwrap());
    first.move_effect(0, 1).unwrap();
    assert_eq!(first.bake(&source).unwrap(), second.bake(&source).unwrap());
    first.effects[0].enabled = false;
    first.effects[1].enabled = false;
    assert_eq!(first.bake(&source).unwrap(), source);
    assert!(matches!(
        first.move_effect(0, 5),
        Err(MediaError::InvalidEdit(_))
    ));
    assert!(matches!(
        first.remove_effect(9),
        Err(MediaError::InvalidEdit(_))
    ));
    // Stack limit.
    let mut full = ImageDocument::new();
    for _ in 0..ImageDocument::MAX_EFFECTS {
        full.add_effect(EffectKind::Brightness { amount: 0.1 })
            .unwrap();
    }
    assert!(matches!(
        full.add_effect(EffectKind::Brightness { amount: 0.1 }),
        Err(MediaError::InvalidEdit(_))
    ));
}

#[test]
fn effect_params_clamp_and_roundtrip() {
    let tint = EffectKind::Tint {
        hue_deg: 400.0,
        strength: 2.0,
    }
    .clamped();
    assert_eq!(
        tint,
        EffectKind::Tint {
            hue_deg: 180.0,
            strength: 1.0
        }
    );
    let params = tint.params();
    assert_eq!(params.len(), 2);
    assert_eq!(params[0].value, 180.0);
    assert_eq!(params[1].value, 1.0);
    let changed = tint.set_param(0, -45.0);
    assert_eq!(
        changed,
        EffectKind::Tint {
            hue_deg: -45.0,
            strength: 1.0
        }
    );
    let changed2 = changed.set_param(1, 0.25);
    assert_eq!(
        changed2,
        EffectKind::Tint {
            hue_deg: -45.0,
            strength: 0.25
        }
    );
    let vignette = EffectKind::Vignette {
        strength: 5.0,
        radius: -1.0,
    }
    .clamped();
    assert_eq!(
        vignette,
        EffectKind::Vignette {
            strength: 1.0,
            radius: 0.1
        }
    );
    let clamped = EffectKind::Brightness { amount: f32::NAN }.clamped();
    assert_eq!(clamped, EffectKind::Brightness { amount: 0.0 });
    for kind in EffectKind::palette() {
        let effect = kind.clamped();
        for index in 0..effect.param_count() {
            let spec = effect.params()[index];
            assert!(spec.min < spec.max);
            let high = effect.set_param(index, 1000.0);
            assert_eq!(high.params()[index].value, spec.max);
            let low = effect.set_param(index, -1000.0);
            assert_eq!(low.params()[index].value, spec.min);
        }
    }
}

#[test]
fn preset_stack_can_be_applied_and_baked() {
    let source = gradient(16, 16);
    let presets = effect_presets();
    assert!(presets.len() >= 6);
    assert!(presets.iter().all(|preset| !preset.id.is_empty()));
    let mut doc = ImageDocument::new();
    for preset in &presets {
        doc.apply_preset(preset);
        let baked = doc.bake(&source).expect("preset bake");
        assert_eq!((baked.width, baked.height), (16, 16));
        if preset.id != "original" {
            assert_ne!(baked, source, "preset {} should change pixels", preset.id);
        }
    }
}
