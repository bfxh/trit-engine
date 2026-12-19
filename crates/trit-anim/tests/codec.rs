use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use trit_anim::{
    AnimError, AnimationClip, Interpolation, Keyframe, KeyframeValue, Marker, Track, TrackProperty,
    TrackTarget, CLIP_FORMAT_VERSION, CLIP_HEADER, MAX_CLIP_TEXT_BYTES, MAX_DURATION_NS,
    MAX_KEYFRAME_TEXT_BYTES,
};
use trit_scene::{EntityId, Q30_ONE};

const S45: i32 = 759_250_125;

const VALID: &str = "trit-anim-clip 1\nname \"demo\"\nduration_ns 100\ntrack 1 translation\nkey 0 linear vec3i(0,0,0)\nend\nmarker 50 \"mid\"\n";

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn id(raw: u64) -> EntityId {
    EntityId::new(raw).unwrap()
}

fn target(entity: u64, property: TrackProperty) -> TrackTarget {
    TrackTarget::new(id(entity), property)
}

fn temp_dir(tag: &str) -> PathBuf {
    let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir =
        std::env::temp_dir().join(format!("trit-anim-{tag}-{}-{counter}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn rich_clip() -> AnimationClip {
    let text_value = "tab\tnewline\nreturn\r quote\" backslash\\ ctrl\u{1}\u{7f} unicode ✓ 中文 é";
    let tracks = vec![
        Track::new(
            target(1, TrackProperty::Translation),
            vec![
                Keyframe::new(
                    0,
                    KeyframeValue::Vec3i([i64::MIN, 0, i64::MAX]),
                    Interpolation::Linear,
                ),
                Keyframe::new(
                    500,
                    KeyframeValue::Vec3i([1, -2, 3]),
                    Interpolation::EaseInOut,
                ),
                Keyframe::new(
                    1_000_000_000,
                    KeyframeValue::Vec3i([4, 5, 6]),
                    Interpolation::Step,
                ),
            ],
        ),
        Track::new(
            target(1, TrackProperty::Rotation),
            vec![
                Keyframe::new(
                    0,
                    KeyframeValue::QuatQ30([0, 0, 0, Q30_ONE]),
                    Interpolation::Step,
                ),
                Keyframe::new(
                    500,
                    KeyframeValue::QuatQ30([0, 0, S45, S45]),
                    Interpolation::EaseIn,
                ),
                Keyframe::new(
                    1_000_000_000,
                    KeyframeValue::QuatQ30([Q30_ONE, 0, 0, 0]),
                    Interpolation::EaseOut,
                ),
            ],
        ),
        Track::new(
            target(1, TrackProperty::Scale),
            vec![
                Keyframe::new(
                    0,
                    KeyframeValue::ScaleQ16([1, 65_536, i32::MAX]),
                    Interpolation::EaseOut,
                ),
                Keyframe::new(
                    1_000_000_000,
                    KeyframeValue::ScaleQ16([2, 2, 2]),
                    Interpolation::SmoothStep,
                ),
            ],
        ),
        Track::new(
            target(2, TrackProperty::Component("vec".to_owned())),
            vec![
                Keyframe::new(
                    0,
                    KeyframeValue::Vec3i([i64::MAX, i64::MIN, -1]),
                    Interpolation::Step,
                ),
                Keyframe::new(10, KeyframeValue::Vec3i([0, 0, 0]), Interpolation::Linear),
            ],
        ),
        Track::new(
            target(2, TrackProperty::Component("flt".to_owned())),
            vec![
                Keyframe::new(0, KeyframeValue::Float(0.0), Interpolation::Step),
                Keyframe::new(1, KeyframeValue::Float(-0.0), Interpolation::Linear),
                Keyframe::new(2, KeyframeValue::Float(1.5), Interpolation::Linear),
                Keyframe::new(3, KeyframeValue::Float(-2.25), Interpolation::Linear),
                Keyframe::new(4, KeyframeValue::Float(f64::MAX), Interpolation::Linear),
                Keyframe::new(5, KeyframeValue::Float(f64::MIN), Interpolation::Linear),
                Keyframe::new(
                    6,
                    KeyframeValue::Float(f64::MIN_POSITIVE),
                    Interpolation::Linear,
                ),
                Keyframe::new(7, KeyframeValue::Float(5.0e-324), Interpolation::Linear),
                Keyframe::new(8, KeyframeValue::Float(1.0e300), Interpolation::Linear),
                Keyframe::new(9, KeyframeValue::Float(-1.0e-300), Interpolation::Linear),
                Keyframe::new(10, KeyframeValue::Float(1.0), Interpolation::Linear),
            ],
        ),
        Track::new(
            target(2, TrackProperty::Component("txt".to_owned())),
            vec![
                Keyframe::new(0, KeyframeValue::Text(String::new()), Interpolation::Step),
                Keyframe::new(
                    1,
                    KeyframeValue::Text("plain".to_owned()),
                    Interpolation::Linear,
                ),
                Keyframe::new(
                    2,
                    KeyframeValue::Text(text_value.to_owned()),
                    Interpolation::Linear,
                ),
                Keyframe::new(
                    3,
                    KeyframeValue::Text("a".repeat(MAX_KEYFRAME_TEXT_BYTES)),
                    Interpolation::Linear,
                ),
            ],
        ),
        Track::new(
            target(3, TrackProperty::Component("int".to_owned())),
            vec![
                Keyframe::new(0, KeyframeValue::Int(i64::MIN), Interpolation::Step),
                Keyframe::new(1, KeyframeValue::Int(i64::MAX), Interpolation::Linear),
                Keyframe::new(2, KeyframeValue::Int(0), Interpolation::SmoothStep),
            ],
        ),
        Track::new(
            target(3, TrackProperty::Component("flag".to_owned())),
            vec![
                Keyframe::new(0, KeyframeValue::Bool(false), Interpolation::Step),
                Keyframe::new(1, KeyframeValue::Bool(true), Interpolation::Linear),
            ],
        ),
    ];
    let markers = vec![
        Marker::new(0, "a"),
        Marker::new(0, "b"),
        Marker::new(500, "quote \"and\" \\ slash"),
        Marker::new(1_000_000_000, "终"),
    ];
    AnimationClip::new("rich \"clip\" \\ ✓", 1_000_000_000, tracks, markers).unwrap()
}

#[test]
fn roundtrip_all_variants_extremes_and_interpolations() {
    assert_eq!(CLIP_FORMAT_VERSION, 1);
    assert_eq!(CLIP_HEADER, "trit-anim-clip 1");
    let clip = rich_clip();
    let text = clip.to_text();
    assert!(text.starts_with("trit-anim-clip 1\nname \"rich \\\"clip\\\" \\\\ ✓\"\n"));
    assert!(text.ends_with('\n'));
    // Negative zero is canonicalized to `0`.
    assert!(text.contains("float:0\n"));
    assert!(text.contains("key 1 linear float:0\n"));
    assert!(!text.contains("float:-0\n"));
    // No raw carriage return or exponent floats in the document.
    assert!(!text.contains('\r'));
    assert!(text.contains("float:1.5\n"));
    assert!(text.contains("int:-9223372036854775808\n"));
    assert!(text.contains("vec3i(-9223372036854775808,0,9223372036854775807)\n"));
    assert!(text.contains("quat(0,0,0,1073741824)\n"));
    assert!(text.contains("scale(1,65536,2147483647)\n"));

    let parsed = AnimationClip::from_text(&text).unwrap();
    assert_eq!(parsed, clip);
    assert_eq!(parsed.to_text(), text);
    parsed.validate().unwrap();

    // Every float (including extreme and subnormal values) survives bit-exactly.
    let expected_bits: Vec<u64> = clip
        .track(id(2), &TrackProperty::Component("flt".to_owned()))
        .unwrap()
        .keyframes
        .iter()
        .map(|key| {
            let value = key.value.as_f64().unwrap();
            if value == 0.0 {
                0.0f64.to_bits()
            } else {
                value.to_bits()
            }
        })
        .collect();
    let parsed_bits: Vec<u64> = parsed
        .track(id(2), &TrackProperty::Component("flt".to_owned()))
        .unwrap()
        .keyframes
        .iter()
        .map(|key| {
            let value = key.value.as_f64().unwrap();
            if value == 0.0 {
                0.0f64.to_bits()
            } else {
                value.to_bits()
            }
        })
        .collect();
    assert_eq!(parsed_bits, expected_bits);
    assert_eq!(parsed_bits.len(), 11);

    // Text values round-trip verbatim, including control characters and unicode.
    let parsed_text = parsed
        .track(id(2), &TrackProperty::Component("txt".to_owned()))
        .unwrap();
    assert_eq!(
        parsed_text.keyframes[2].value.as_str().unwrap(),
        "tab\tnewline\nreturn\r quote\" backslash\\ ctrl\u{1}\u{7f} unicode ✓ 中文 é"
    );
    assert_eq!(
        parsed_text.keyframes[3].value.as_str().unwrap().len(),
        MAX_KEYFRAME_TEXT_BYTES
    );
    // Round-tripping again is byte-stable.
    assert_eq!(
        AnimationClip::from_text(&parsed.to_text())
            .unwrap()
            .to_text(),
        text
    );
}

#[test]
fn text_is_canonical_and_deterministic() {
    let clip = AnimationClip::new(
        "demo",
        500,
        vec![
            Track::new(
                target(2, TrackProperty::Component("hp".to_owned())),
                vec![Keyframe::new(0, KeyframeValue::Int(1), Interpolation::Step)],
            ),
            Track::new(
                target(1, TrackProperty::Translation),
                vec![
                    Keyframe::new(0, KeyframeValue::Vec3i([0, 0, 0]), Interpolation::Linear),
                    Keyframe::new(
                        500,
                        KeyframeValue::Vec3i([10, -20, 30]),
                        Interpolation::Step,
                    ),
                ],
            ),
        ],
        vec![Marker::new(0, "start"), Marker::new(500, "done")],
    )
    .unwrap();
    let expected = "trit-anim-clip 1\nname \"demo\"\nduration_ns 500\ntrack 1 translation\nkey 0 linear vec3i(0,0,0)\nkey 500 step vec3i(10,-20,30)\nend\ntrack 2 component:hp\nkey 0 step int:1\nend\nmarker 0 \"start\"\nmarker 500 \"done\"\n";
    assert_eq!(clip.to_text(), expected);
    assert_eq!(clip.to_text(), clip.to_text());
    assert_eq!(clip.try_to_text().unwrap(), expected);
    let parsed = AnimationClip::from_text(expected).unwrap();
    assert_eq!(parsed, clip);
    assert_eq!(parsed.to_text(), expected);
    // A trailing newline is optional when parsing.
    let without_newline = expected.strip_suffix('\n').unwrap();
    assert_eq!(AnimationClip::from_text(without_newline).unwrap(), clip);
}

#[test]
fn text_uses_every_interpolation_token() {
    let interpolations = [
        (Interpolation::Step, "step"),
        (Interpolation::Linear, "linear"),
        (Interpolation::EaseIn, "easein"),
        (Interpolation::EaseOut, "easeout"),
        (Interpolation::EaseInOut, "easeinout"),
        (Interpolation::SmoothStep, "smoothstep"),
    ];
    let keys: Vec<Keyframe> = interpolations
        .iter()
        .enumerate()
        .map(|(index, (interpolation, _))| {
            Keyframe::new(
                index as u64,
                KeyframeValue::Float(index as f64),
                *interpolation,
            )
        })
        .collect();
    let clip = AnimationClip::new(
        "tokens",
        10,
        vec![Track::new(
            target(1, TrackProperty::Component("v".to_owned())),
            keys,
        )],
        Vec::new(),
    )
    .unwrap();
    let text = clip.to_text();
    for (_, token) in interpolations {
        assert!(
            text.contains(&format!(" {token} float:")),
            "missing token {token} in\n{text}"
        );
    }
    let parsed = AnimationClip::from_text(&text).unwrap();
    assert_eq!(parsed, clip);
    for (key, (interpolation, _)) in parsed.tracks()[0]
        .keyframes
        .iter()
        .zip(interpolations.iter())
    {
        assert_eq!(key.interpolation, *interpolation);
    }
}

#[test]
fn text_roundtrips_unicode_names_and_escapes() {
    let long_name = format!("{}{}", "é".repeat(31), "ab"); // 62 + 2 = 64 bytes
    assert_eq!(long_name.len(), 64);
    let clip = AnimationClip::new(
        long_name.clone(),
        10,
        vec![Track::new(
            target(1, TrackProperty::Component("标签".to_owned())),
            Vec::new(),
        )],
        Vec::new(),
    );
    // Component names are ASCII-only, so the above must fail validation.
    assert!(clip.is_err());

    let clip = AnimationClip::new(
        long_name.clone(),
        10,
        Vec::new(),
        vec![
            Marker::new(0, "first \"quoted\" \\ marker"),
            Marker::new(10, "第二 ✓"),
        ],
    )
    .unwrap();
    let text = clip.to_text();
    assert!(text.contains("name \"éé"));
    assert!(text.contains("marker 0 \"first \\\"quoted\\\" \\\\ marker\"\n"));
    assert!(text.contains("marker 10 \"第二 ✓\"\n"));
    let parsed = AnimationClip::from_text(&text).unwrap();
    assert_eq!(parsed, clip);
    assert_eq!(parsed.name(), long_name);
    assert_eq!(parsed.to_text(), text);
}

#[test]
fn text_rejects_bad_header_names_and_truncation() {
    assert!(AnimationClip::from_text(VALID).is_ok());

    let cases: Vec<(&str, String)> = vec![
        ("empty document", String::new()),
        ("just newline", "\n".to_string()),
        (
            "wrong magic",
            VALID.replace("trit-anim-clip 1", "trit-anim-clip 2"),
        ),
        (
            "wrong product",
            VALID.replace("trit-anim-clip 1", "trit-clip 1"),
        ),
        (
            "header trailing space",
            VALID.replace("trit-anim-clip 1\n", "trit-anim-clip 1 \n"),
        ),
        ("missing name line", "trit-anim-clip 1\n".to_string()),
        (
            "name not quoted",
            VALID.replace("name \"demo\"", "name demo"),
        ),
        ("name missing", VALID.replace("name \"demo\"\n", "")),
        (
            "name bad escape",
            VALID.replace("name \"demo\"", "name \"de\\qmo\""),
        ),
        (
            "name newline escape",
            VALID.replace("name \"demo\"", "name \"de\\nmo\""),
        ),
        ("name empty", VALID.replace("name \"demo\"", "name \"\"")),
        (
            "name too long",
            VALID.replace("name \"demo\"", &format!("name \"{}\"", "x".repeat(65))),
        ),
        (
            "name trailing chars",
            VALID.replace("name \"demo\"", "name \"demo\" extra"),
        ),
        (
            "name raw tab",
            VALID.replace("name \"demo\"", "name \"de\tmo\""),
        ),
        (
            "missing duration",
            "trit-anim-clip 1\nname \"demo\"\n".to_string(),
        ),
        (
            "duration zero",
            VALID.replace("duration_ns 100", "duration_ns 0"),
        ),
        (
            "duration too large",
            VALID.replace(
                "duration_ns 100",
                &format!("duration_ns {}", MAX_DURATION_NS + 1),
            ),
        ),
        (
            "duration non canonical",
            VALID.replace("duration_ns 100", "duration_ns 0100"),
        ),
        (
            "duration plus sign",
            VALID.replace("duration_ns 100", "duration_ns +100"),
        ),
        (
            "duration not a number",
            VALID.replace("duration_ns 100", "duration_ns abc"),
        ),
        (
            "duration extra token",
            VALID.replace("duration_ns 100", "duration_ns 100 200"),
        ),
        ("extra trailing blank line", format!("{VALID}\n")),
        ("crlf document", VALID.replace('\n', "\r\n")),
        (
            "unknown top-level field",
            VALID.replace("duration_ns 100\n", "duration_ns 100\nbogus 1\n"),
        ),
        ("trailing data after marker", format!("{VALID}extra\n")),
        (
            "marker without name",
            format!("{}marker 60\n", VALID.split("marker").next().unwrap()),
        ),
    ];
    for (label, text) in cases {
        let error = AnimationClip::from_text(&text).expect_err(label);
        assert!(
            matches!(error, AnimError::Parse { .. }),
            "{label}: unexpected error {error:?}"
        );
    }
    // Line numbers are 1-based and point at the offending line.
    let error =
        AnimationClip::from_text(&VALID.replace("duration_ns 100", "duration_ns 0")).unwrap_err();
    assert!(
        matches!(error, AnimError::Parse { line: 3, .. }),
        "{error:?}"
    );
    let error = AnimationClip::from_text(&format!("{VALID}\n")).unwrap_err();
    assert!(
        matches!(error, AnimError::Parse { line: 8, .. }),
        "{error:?}"
    );
}

#[test]
fn text_rejects_duplicate_unsorted_and_malformed_tracks() {
    let header = "trit-anim-clip 1\nname \"t\"\nduration_ns 100\n";
    let cases: Vec<(&str, String)> = vec![
        (
            "duplicate track",
            format!("{header}track 1 translation\nkey 0 step vec3i(0,0,0)\nend\ntrack 1 translation\nkey 0 step vec3i(0,0,0)\nend\n"),
        ),
        (
            "entity order descending",
            format!("{header}track 2 translation\nkey 0 step vec3i(0,0,0)\nend\ntrack 1 translation\nkey 0 step vec3i(0,0,0)\nend\n"),
        ),
        (
            "property order descending",
            format!("{header}track 1 scale\nkey 0 step scale(1,1,1)\nend\ntrack 1 translation\nkey 0 step vec3i(0,0,0)\nend\n"),
        ),
        (
            "component before typed",
            format!("{header}track 1 component:hp\nkey 0 step int:1\nend\ntrack 1 translation\nkey 0 step vec3i(0,0,0)\nend\n"),
        ),
        (
            "components out of order",
            format!("{header}track 1 component:hp\nkey 0 step int:1\nend\ntrack 1 component:armor\nkey 0 step int:1\nend\n"),
        ),
        (
            "entity zero",
            format!("{header}track 0 translation\nkey 0 step vec3i(0,0,0)\nend\n"),
        ),
        (
            "entity non canonical",
            format!("{header}track 01 translation\nkey 0 step vec3i(0,0,0)\nend\n"),
        ),
        (
            "unknown property",
            format!("{header}track 1 position\nkey 0 step vec3i(0,0,0)\nend\n"),
        ),
        (
            "invalid component name",
            format!("{header}track 1 component:Health\nkey 0 step int:1\nend\n"),
        ),
        (
            "reserved transform component",
            format!("{header}track 1 component:transform\nkey 0 step int:1\nend\n"),
        ),
        (
            "track line extra token",
            format!("{header}track 1 translation extra\nkey 0 step vec3i(0,0,0)\nend\n"),
        ),
        (
            "track line missing property",
            format!("{header}track 1\nkey 0 step vec3i(0,0,0)\nend\n"),
        ),
        (
            "missing end",
            format!("{header}track 1 translation\nkey 0 step vec3i(0,0,0)\n"),
        ),
        (
            "empty track",
            format!("{header}track 1 translation\nend\n"),
        ),
        (
            "unknown line in track",
            format!("{header}track 1 translation\nkey 0 step vec3i(0,0,0)\nbogus\nend\n"),
        ),
    ];
    for (label, text) in cases {
        let error = AnimationClip::from_text(&text).expect_err(label);
        assert!(
            matches!(error, AnimError::Parse { .. }),
            "{label}: unexpected error {error:?}"
        );
    }
    // Duplicate track is reported on the second track header line (line 7).
    let duplicate = format!("{header}track 1 translation\nkey 0 step vec3i(0,0,0)\nend\ntrack 1 translation\nkey 0 step vec3i(0,0,0)\nend\n");
    let error = AnimationClip::from_text(&duplicate).unwrap_err();
    assert!(
        matches!(&error, AnimError::Parse { line: 7, message } if message.contains("duplicate")),
        "{error:?}"
    );
}

#[test]
fn text_rejects_invalid_keys_and_values() {
    let header = "trit-anim-clip 1\nname \"t\"\nduration_ns 100\n";
    let track = |keys: &str| format!("{header}track 1 translation\n{keys}end\n");
    let cases: Vec<(&str, String)> = vec![
        (
            "equal key times",
            track("key 10 step vec3i(0,0,0)\nkey 10 step vec3i(1,0,0)\n"),
        ),
        (
            "descending key times",
            track("key 20 step vec3i(0,0,0)\nkey 10 step vec3i(1,0,0)\n"),
        ),
        (
            "key time beyond duration",
            track("key 0 step vec3i(0,0,0)\nkey 101 step vec3i(1,0,0)\n"),
        ),
        ("unknown interpolation", track("key 0 cubic vec3i(0,0,0)\n")),
        ("unknown value", track("key 0 step number:1\n")),
        ("translation with float", track("key 0 step float:1.5\n")),
        ("translation with int", track("key 0 step int:3\n")),
        ("translation with scale", track("key 0 step scale(1,1,1)\n")),
        ("missing value", track("key 0 step\n")),
        ("missing interpolation and value", track("key 0\n")),
        (
            "non canonical key time",
            track("key 00 step vec3i(0,0,0)\n"),
        ),
        ("vec3i wrong arity", track("key 0 step vec3i(1,2)\n")),
        ("vec3i non canonical", track("key 0 step vec3i(01,0,0)\n")),
        ("vec3i trailing junk", track("key 0 step vec3i(1,2,3)x\n")),
        ("vec3i empty component", track("key 0 step vec3i(1,,3)\n")),
    ];
    for (label, text) in cases {
        let error = AnimationClip::from_text(&text).expect_err(label);
        assert!(
            matches!(error, AnimError::Parse { .. }),
            "{label}: unexpected error {error:?}"
        );
    }

    // Rotation, scale, component and float rules.
    let rotation = |value: &str| format!("{header}track 1 rotation\nkey 0 step {value}\nend\n");
    let scale = |value: &str| format!("{header}track 1 scale\nkey 0 step {value}\nend\n");
    let component = |value: &str| format!("{header}track 1 component:v\nkey 0 step {value}\nend\n");
    let mut more: Vec<(&str, String)> = vec![
        ("rotation with vec3i", rotation("vec3i(0,0,0)")),
        ("rotation wrong arity", rotation("quat(0,0,0)")),
        (
            "rotation non canonical",
            rotation("quat(0,0,0,01073741824)"),
        ),
        ("quat zero norm", rotation("quat(0,0,0,0)")),
        ("quat non unit norm", rotation("quat(1,0,0,0)")),
        (
            "quat double unit",
            rotation("quat(1073741824,0,0,1073741824)"),
        ),
        ("quat overflow i32", rotation("quat(2147483648,0,0,0)")),
        ("quat unterminated", rotation("quat(0,0,0,1073741824")),
        ("scale with vec3i", scale("vec3i(1,1,1)")),
        ("scale zero axis", scale("scale(1,0,1)")),
        ("scale negative axis", scale("scale(1,-1,1)")),
        ("scale wrong arity", scale("scale(1,1)")),
        ("component quat", component("quat(0,0,0,1073741824)")),
        ("component scale", component("scale(1,1,1)")),
        ("float nan", component("float:NaN")),
        ("float inf", component("float:inf")),
        ("float negative inf", component("float:-inf")),
        ("float exponent spelling", component("float:1e3")),
        ("float negative zero", component("float:-0")),
        ("float trailing dot", component("float:1.")),
        ("float empty", component("float:")),
        ("int leading zero", component("int:01")),
        ("int plus sign", component("int:+1")),
        ("int negative zero", component("int:-0")),
        ("int overflow", component("int:9223372036854775808")),
        ("bool bad spelling", component("bool:TRUE")),
        ("text trailing chars", component("text:\"a\"b")),
        ("text unterminated", component("text:\"abc")),
        ("text bad escape", component("text:\"a\\qb\"")),
        ("text bad unicode escape", component("text:\"\\u{110000}\"")),
        (
            "text too long",
            component(&format!(
                "text:\"{}\"",
                "x".repeat(MAX_KEYFRAME_TEXT_BYTES + 1)
            )),
        ),
        (
            "mixed value types",
            format!("{header}track 1 component:v\nkey 0 step int:1\nkey 1 step float:1\nend\n"),
        ),
    ];
    for (label, text) in more.drain(..) {
        let error = AnimationClip::from_text(&text).expect_err(label);
        assert!(
            matches!(error, AnimError::Parse { .. }),
            "{label}: unexpected error {error:?}"
        );
    }

    // Marker rules.
    let markers: Vec<(&str, String)> = vec![
        (
            "marker beyond duration",
            format!("{header}marker 101 \"x\"\n"),
        ),
        (
            "marker time non canonical",
            format!("{header}marker 01 \"x\"\n"),
        ),
        (
            "marker descending",
            format!("{header}marker 10 \"b\"\nmarker 10 \"a\"\n"),
        ),
        (
            "marker duplicate",
            format!("{header}marker 10 \"a\"\nmarker 10 \"a\"\n"),
        ),
        (
            "marker times descending",
            format!("{header}marker 20 \"a\"\nmarker 10 \"b\"\n"),
        ),
        ("marker empty name", format!("{header}marker 0 \"\"\n")),
        (
            "marker newline escape",
            format!("{header}marker 0 \"a\\nb\"\n"),
        ),
        (
            "marker name too long",
            format!("{header}marker 0 \"{}\"\n", "x".repeat(65)),
        ),
        ("marker unquoted", format!("{header}marker 0 plain\n")),
        (
            "marker trailing chars",
            format!("{header}marker 0 \"a\" extra\n"),
        ),
        ("marker missing name", format!("{header}marker 0\n")),
    ];
    for (label, text) in markers {
        let error = AnimationClip::from_text(&text).expect_err(label);
        assert!(
            matches!(error, AnimError::Parse { .. }),
            "{label}: unexpected error {error:?}"
        );
    }

    // Valid edge spellings parse cleanly.
    let valid = format!(
        "{header}track 1 component:v\nkey 0 step int:-9223372036854775808\nkey 1 step float:1.5\nkey 2 step text:\"a\\\\b\\\"c\\n\\u{{7f}}\"\nend\n"
    );
    // Mixed types in one track are still rejected, so split into three tracks.
    assert!(AnimationClip::from_text(&valid).is_err());
    for (index, value) in [
        "int:-9223372036854775808",
        "float:1.5",
        "text:\"a\\\\b\\\"c\\n\\u{7f}\"",
    ]
    .into_iter()
    .enumerate()
    {
        let text = format!("{header}track 1 component:c{index}\nkey 0 step {value}\nend\n");
        AnimationClip::from_text(&text).unwrap_or_else(|error| panic!("{value}: {error:?}"));
    }
    AnimationClip::from_text(&rotation("quat(0,0,0,1073741824)")).unwrap();
    AnimationClip::from_text(&rotation("quat(0,0,0,1073741825)")).unwrap();
    AnimationClip::from_text(&scale("scale(1,65536,2147483647)")).unwrap();
    AnimationClip::from_text(&component("float:0")).unwrap();
    AnimationClip::from_text(&component("bool:true")).unwrap();
}

#[test]
fn text_rejects_oversized_documents_and_limits() {
    // Document larger than 4 MiB is rejected before parsing.
    let huge = format!("trit-anim-clip 1\n{}", "x".repeat(MAX_CLIP_TEXT_BYTES));
    assert_eq!(
        AnimationClip::from_text(&huge).unwrap_err(),
        AnimError::TextTooLarge {
            bytes: huge.len(),
            limit: MAX_CLIP_TEXT_BYTES,
        }
    );

    let header = "trit-anim-clip 1\nname \"t\"\nduration_ns 1000000\n";

    // 1025 tracks exceed MAX_TRACKS.
    let mut too_many_tracks = String::from(header);
    for entity in 1..=1025u64 {
        too_many_tracks.push_str(&format!(
            "track {entity} translation\nkey 0 step vec3i(0,0,0)\nend\n"
        ));
    }
    let error = AnimationClip::from_text(&too_many_tracks).unwrap_err();
    assert!(
        matches!(&error, AnimError::Parse { line, message } if *line == 4 + 3 * 1024 && message.contains("track count")),
        "{error:?}"
    );

    // 1025 markers exceed MAX_MARKERS.
    let mut too_many_markers = String::from(header);
    for index in 0..=1024u64 {
        too_many_markers.push_str(&format!("marker {index} \"m{index}\"\n"));
    }
    let error = AnimationClip::from_text(&too_many_markers).unwrap_err();
    assert!(
        matches!(&error, AnimError::Parse { message, .. } if message.contains("marker")),
        "{error:?}"
    );

    // 4097 keys in one track exceed MAX_KEYFRAMES_PER_TRACK.
    let mut too_many_keys = String::from(header);
    too_many_keys.push_str("track 1 translation\n");
    for index in 0..=4096u64 {
        too_many_keys.push_str(&format!("key {index} step vec3i(0,0,0)\n"));
    }
    too_many_keys.push_str("end\n");
    let error = AnimationClip::from_text(&too_many_keys).unwrap_err();
    assert!(
        matches!(&error, AnimError::Parse { message, .. } if message.contains("4096")),
        "{error:?}"
    );

    // 17 tracks x 4096 keys exceed MAX_TOTAL_KEYFRAMES (65536).
    let mut too_many_total = String::from(header);
    for entity in 1..=17u64 {
        too_many_total.push_str(&format!("track {entity} translation\n"));
        for index in 0..4096u64 {
            too_many_total.push_str(&format!("key {index} step vec3i(0,0,0)\n"));
        }
        too_many_total.push_str("end\n");
    }
    let error = AnimationClip::from_text(&too_many_total).unwrap_err();
    assert!(
        matches!(&error, AnimError::Parse { line, message } if *line > 0 && message.contains("total keyframe")),
        "{error:?}"
    );

    // try_to_text / save reject a clip whose text exceeds the 4 MiB limit.
    let big_text = "b".repeat(MAX_KEYFRAME_TEXT_BYTES);
    let keys: Vec<Keyframe> = (0..1_100u64)
        .map(|index| {
            Keyframe::new(
                index,
                KeyframeValue::Text(big_text.clone()),
                Interpolation::Step,
            )
        })
        .collect();
    let big_clip = AnimationClip::new(
        "big",
        2_000,
        vec![Track::new(
            target(1, TrackProperty::Component("blob".to_owned())),
            keys,
        )],
        Vec::new(),
    )
    .unwrap();
    assert!(big_clip.to_text().len() > MAX_CLIP_TEXT_BYTES);
    let error = big_clip.try_to_text().unwrap_err();
    assert!(matches!(error, AnimError::TextTooLarge { .. }), "{error:?}");
    assert!(matches!(
        AnimationClip::from_text(&big_clip.to_text()).unwrap_err(),
        AnimError::TextTooLarge { .. }
    ));
    let dir = temp_dir("big");
    let path = dir.join("big.tritanim");
    assert!(matches!(
        big_clip.save(&path).unwrap_err(),
        AnimError::TextTooLarge { .. }
    ));
    assert!(!path.exists());
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn save_load_roundtrip_overwrite_and_atomic_cleanup() {
    let dir = temp_dir("save");
    let path = dir.join("walk cycle.tritanim");
    let first = rich_clip();
    first.save(&path).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), first.to_text());
    assert_eq!(AnimationClip::load(&path).unwrap(), first);
    // Only the destination file exists (temporary files are renamed/cleaned).
    let entries: Vec<String> = fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(entries, vec!["walk cycle.tritanim".to_owned()]);

    // Overwriting an existing file replaces it atomically.
    let second = AnimationClip::new(
        "second",
        50,
        vec![Track::new(
            target(7, TrackProperty::Component("score".to_owned())),
            vec![Keyframe::new(
                50,
                KeyframeValue::Int(-9),
                Interpolation::Step,
            )],
        )],
        vec![Marker::new(0, "go")],
    )
    .unwrap();
    second.save(&path).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), second.to_text());
    assert_eq!(AnimationClip::load(&path).unwrap(), second);
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);

    // Saving into a missing directory fails cleanly.
    let missing = dir.join("no-such-dir").join("clip.tritanim");
    assert!(matches!(
        second.save(&missing).unwrap_err(),
        AnimError::Io(_)
    ));
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn load_rejects_missing_bad_utf8_oversized_and_bad_text() {
    let dir = temp_dir("load");
    // Missing file.
    let missing = dir.join("missing.tritanim");
    assert!(matches!(
        AnimationClip::load(&missing).unwrap_err(),
        AnimError::Io(_)
    ));

    // Invalid UTF-8.
    let bad_utf8 = dir.join("bad-utf8.tritanim");
    fs::write(&bad_utf8, [0xff, 0xfe, 0x00, 0x80]).unwrap();
    assert!(matches!(
        AnimationClip::load(&bad_utf8).unwrap_err(),
        AnimError::Parse { line: 0, .. }
    ));

    // Valid UTF-8 but invalid clip text.
    let bad_text = dir.join("bad.tritanim");
    fs::write(&bad_text, "trit-anim-clip 1\nname \"x\"\nduration_ns 0\n").unwrap();
    assert!(matches!(
        AnimationClip::load(&bad_text).unwrap_err(),
        AnimError::Parse { line: 3, .. }
    ));

    // Oversized file is rejected before parsing.
    let oversized = dir.join("oversized.tritanim");
    let mut bytes = Vec::with_capacity(MAX_CLIP_TEXT_BYTES + 1);
    bytes.resize(MAX_CLIP_TEXT_BYTES + 1, b'x');
    fs::write(&oversized, &bytes).unwrap();
    assert!(matches!(
        AnimationClip::load(&oversized).unwrap_err(),
        AnimError::TextTooLarge {
            bytes,
            limit: MAX_CLIP_TEXT_BYTES,
        } if bytes == MAX_CLIP_TEXT_BYTES + 1
    ));

    // Valid file loads.
    let good = dir.join("good.tritanim");
    fs::write(&good, VALID).unwrap();
    let clip = AnimationClip::load(&good).unwrap();
    assert_eq!(clip.name(), "demo");
    assert_eq!(clip.duration_ns(), 100);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn text_roundtrip_empty_clip_and_single_key_tracks() {
    let empty = AnimationClip::new("empty", 1, Vec::new(), Vec::new()).unwrap();
    let expected = "trit-anim-clip 1\nname \"empty\"\nduration_ns 1\n";
    assert_eq!(empty.to_text(), expected);
    assert_eq!(AnimationClip::from_text(expected).unwrap(), empty);

    let single = AnimationClip::new(
        "single",
        1,
        vec![
            Track::new(
                target(1, TrackProperty::Rotation),
                vec![Keyframe::new(
                    1,
                    KeyframeValue::QuatQ30([0, 0, 0, Q30_ONE]),
                    Interpolation::Step,
                )],
            ),
            Track::new(
                target(1, TrackProperty::Scale),
                vec![Keyframe::new(
                    0,
                    KeyframeValue::ScaleQ16([1, 1, 1]),
                    Interpolation::Linear,
                )],
            ),
        ],
        vec![Marker::new(0, "z"), Marker::new(1, "a")],
    )
    .unwrap();
    let text = single.to_text();
    assert_eq!(AnimationClip::from_text(&text).unwrap(), single);
    assert!(!text.contains('\r'));
    assert_eq!(AnimationClip::from_text(&text).unwrap().to_text(), text);
}
