mod common;

use trit_cook::{
    validate_asset_path, AssetGuid, AssetPath, ContentHash, CookError, ImporterId, PathViolation,
    MAX_ASSET_PATH_BYTES, MAX_IMPORTER_ID_BYTES,
};

#[test]
fn guid_parsing_and_formatting() {
    let raw = AssetGuid::from_bytes([0xab; 16]);
    assert_eq!(raw.as_bytes(), &[0xab; 16]);
    assert_eq!(raw.to_hex(), "ab".repeat(16));
    assert_eq!(raw.to_string(), "abababab-abab-abab-abab-abababababab");
    assert_eq!(raw.to_string().parse::<AssetGuid>().unwrap(), raw);
    assert_eq!(raw.to_hex().parse::<AssetGuid>().unwrap(), raw);
    assert_eq!(
        "ABABABABABABABABABABABABABABABAB"
            .parse::<AssetGuid>()
            .unwrap(),
        raw
    );
    assert_eq!(AssetGuid::from_hex(&"AB".repeat(16)).unwrap(), raw);
    assert_eq!(AssetGuid::try_from(raw.to_hex().as_str()).unwrap(), raw);
    assert!(AssetGuid::nil().is_nil());
    assert!(!raw.is_nil());
    assert_eq!(AssetGuid::nil().to_hex(), "0".repeat(32));

    let bad_inputs = [
        "",
        "ab",
        "abababababababababababababababa",
        "zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz",
        "{abababab-abab-abab-abab-abababababab}",
        " abababab-abab-abab-abab-abababababab",
        "ababab-abab-abab-abab-ababababababab",
        "abababab-abab-abab-abab-abababababab-",
    ];
    for input in bad_inputs {
        assert!(
            matches!(
                input.parse::<AssetGuid>(),
                Err(CookError::InvalidGuid { .. })
            ),
            "expected InvalidGuid for {input:?}"
        );
        assert!(matches!(
            AssetGuid::from_hex(input),
            Err(CookError::InvalidGuid { .. })
        ));
    }
}

#[test]
fn importer_id_rules() {
    for good in [
        "a",
        "echo",
        "tex.png-1_a",
        &"a".repeat(MAX_IMPORTER_ID_BYTES),
    ] {
        let id = ImporterId::new(good).unwrap();
        assert_eq!(id.as_str(), good);
        assert_eq!(id.to_string(), good);
        assert_eq!(good.parse::<ImporterId>().unwrap(), id);
        assert_eq!(ImporterId::try_from(good).unwrap(), id);
    }
    let too_long = "a".repeat(MAX_IMPORTER_ID_BYTES + 1);
    for bad in ["", "Echo", "bad name", "a/b", "a:b", "é", too_long.as_str()] {
        assert!(
            matches!(
                ImporterId::new(bad),
                Err(CookError::InvalidImporterId { .. })
            ),
            "expected InvalidImporterId for {bad:?}"
        );
    }
}

#[test]
fn asset_path_rules() {
    for good in [
        "a",
        "textures/hero.png",
        "a/b/c-d_e.f",
        &"x".repeat(MAX_ASSET_PATH_BYTES),
    ] {
        validate_asset_path(good).unwrap();
        let path = AssetPath::new(good).unwrap();
        assert_eq!(path.as_str(), good);
        assert_eq!(path.to_string(), good);
        assert_eq!(good.parse::<AssetPath>().unwrap(), path);
    }

    let cases: [(&str, PathViolation); 10] = [
        ("", PathViolation::Empty),
        ("/absolute", PathViolation::LeadingSlash),
        ("a\\b", PathViolation::Backslash),
        ("C:/drive", PathViolation::Colon),
        ("stream:name", PathViolation::Colon),
        ("a\u{0001}b", PathViolation::ControlCharacter),
        ("a//b", PathViolation::EmptyComponent),
        ("a/", PathViolation::EmptyComponent),
        ("a/./b", PathViolation::CurrentDirectory),
        ("a/../b", PathViolation::ParentDirectory),
    ];
    for (input, expected) in cases {
        match validate_asset_path(input) {
            Err(CookError::InvalidPath { path, violation }) => {
                assert_eq!(path, input);
                assert_eq!(violation, expected, "input {input:?}");
            }
            other => panic!("unexpected result for {input:?}: {other:?}"),
        }
        assert!(AssetPath::new(input).is_err());
    }

    let too_long = "x".repeat(MAX_ASSET_PATH_BYTES + 1);
    assert!(matches!(
        validate_asset_path(&too_long),
        Err(CookError::InvalidPath {
            violation: PathViolation::TooLong { limit },
            ..
        }) if limit == MAX_ASSET_PATH_BYTES
    ));
}

#[test]
fn content_hash_is_stable_and_hex_roundtrips() {
    // FNV-1a 128-bit offset basis is the hash of the empty input.
    assert_eq!(
        ContentHash::of(b"").to_hex(),
        "6c62272e07bb014262b821756295c58d"
    );
    let hello = ContentHash::of(b"hello");
    assert_eq!(hello, ContentHash::of(b"hello"));
    assert_ne!(hello, ContentHash::of(b"hellp"));
    assert_ne!(hello, ContentHash::of(b""));
    assert_eq!(hello.as_bytes().len(), 16);
    assert_eq!(hello.to_hex().len(), 32);
    assert_eq!(hello.to_hex(), hello.to_string());
    assert_eq!(hello.to_hex().parse::<ContentHash>().unwrap(), hello);
    assert_eq!(ContentHash::from_hex(&hello.to_hex()).unwrap(), hello);
    assert_eq!(
        ContentHash::try_from(hello.to_hex().to_ascii_uppercase().as_str()).unwrap(),
        hello
    );
    assert_eq!(ContentHash::from_bytes(*hello.as_bytes()), hello);

    for bad in ["", "abc", &"zz".repeat(16), &format!("{}0", hello.to_hex())] {
        assert!(matches!(
            ContentHash::from_hex(bad),
            Err(CookError::InvalidHash { .. })
        ));
    }
}
