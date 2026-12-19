use trit_assets::json::{
    parse_json, to_canonical_text, JsonValue, MAX_JSON_DEPTH, MAX_JSON_INPUT_BYTES, MAX_JSON_NODES,
    MAX_JSON_NUMBER_BYTES, MAX_JSON_STRING_BYTES,
};

#[test]
fn canonicalizes_objects_arrays_and_numbers() {
    let input = r#"
    {
        "b" : [ 1, true , null , -0, 1.0, 1e10, 1E+2, 0.50, -12.5e-3 ],
        "a" : { "z": "x", "a": false }
    }
    "#;
    let value = parse_json(input).expect("valid JSON");
    let canonical = to_canonical_text(&value).expect("canonical");
    assert_eq!(
        canonical,
        r#"{"a":{"a":false,"z":"x"},"b":[1,true,null,-0,1.0,1e10,1E+2,0.50,-12.5e-3]}"#
    );
    // Number tokens are preserved verbatim, including -0 and exponent spelling.
    let Some(JsonValue::Array(items)) = value.as_object().and_then(|map| map.get("b")) else {
        panic!("expected b array");
    };
    assert_eq!(items.get(3).and_then(JsonValue::as_number), Some("-0"));
    assert_eq!(items.get(4).and_then(JsonValue::as_number), Some("1.0"));
    assert_eq!(items.get(5).and_then(JsonValue::as_number), Some("1e10"));

    // Object keys sort by UTF-8 byte order: "a" < "z" < "é".
    let unicode = parse_json(r#"{"é":1,"z":2,"a":3}"#).expect("valid");
    assert_eq!(
        to_canonical_text(&unicode).expect("canonical"),
        r#"{"a":3,"z":2,"é":1}"#
    );
}

#[test]
fn decodes_escapes_surrogate_pairs_and_reencodes_deterministically() {
    let input = r#""\"\\\/\b\f\n\r\t\u0041\u00e9\uD83D\uDE00""#;
    let value = parse_json(input).expect("valid escapes");
    let decoded = value.as_str().expect("string");
    assert_eq!(decoded, "\"\\/\u{0008}\u{000C}\n\r\tAé😀");
    let canonical = to_canonical_text(&value).expect("canonical");
    assert_eq!(canonical, r#""\"\\/\b\f\n\r\tAé😀""#);

    // Other control characters use lowercase \u00xx; DEL stays raw.
    let control = parse_json(r#""\u0001\u001F\u007f""#).expect("valid");
    let canonical = to_canonical_text(&control).expect("canonical");
    assert_eq!(canonical, "\"\\u0001\\u001f\u{007f}\"");
}

#[test]
fn roundtrip_is_byte_stable() {
    let input = r#"
    {
      "array": [1, 2.5, 3e-7, true, false, null, "text with \"quotes\" and \\ and \u00e9"],
      "nested": {"b": {"c": [{}]}, "a": [[], {}]},
      "empty_object": {},
      "empty_string": ""
    }
    "#;
    let first = parse_json(input).expect("parse");
    let canonical = to_canonical_text(&first).expect("canonical");
    let second = parse_json(&canonical).expect("reparse");
    assert_eq!(first, second);
    let canonical_again = to_canonical_text(&second).expect("canonical again");
    assert_eq!(canonical.as_bytes(), canonical_again.as_bytes());
    assert!(!canonical.contains('\n'));
    assert!(!canonical.contains(": "));
    assert!(!canonical.contains(", "));
}

#[test]
fn accepts_scalar_documents_and_empty_containers() {
    for (input, expected) in [
        ("null", "null"),
        (" true ", "true"),
        ("false", "false"),
        ("0", "0"),
        ("-0", "-0"),
        ("\"\"", "\"\""),
        ("[]", "[]"),
        ("{}", "{}"),
        ("[ ]", "[]"),
        ("{ }", "{}"),
    ] {
        let value = parse_json(input).expect("valid JSON");
        assert_eq!(to_canonical_text(&value).expect("canonical"), expected);
    }
}

#[test]
fn rejects_invalid_syntax() {
    let bad_inputs = [
        "",
        "   ",
        "01",
        "-01",
        "+1",
        ".5",
        "1.",
        "1e",
        "1e+",
        "--1",
        "1.2.3",
        "tru",
        "nul",
        "NaN",
        "Infinity",
        "-Infinity",
        "true false",
        "{} {}",
        "[] []",
        "[1,]",
        "{\"a\":1,}",
        "{\"a\" 1}",
        "{a:1}",
        "[1 2]",
        "\"unterminated",
        "\"bad\\xescape\"",
        "\"\\u12\"",
        "\"\\u12xz\"",
        "\"\\uD800\"",
        "\"\\uDC00\"",
        "\"\\uD800\\u0041\"",
        "\"a\nb\"",
        "\"a\u{0001}b\"",
        "{'a':1}",
        "[1,2",
        "{\"a\":1",
        "{\"a\":}",
    ];
    for input in bad_inputs {
        let error = parse_json(input).expect_err("must be rejected");
        assert!(
            error.to_string().starts_with("invalid JSON at byte "),
            "unexpected error for {input:?}: {error}"
        );
    }
}

#[test]
fn rejects_duplicate_object_keys() {
    let error = parse_json(r#"{"a":1,"a":2}"#).expect_err("duplicate key");
    assert!(
        error.message.contains("duplicate object key \"a\""),
        "{error}"
    );
    let error = parse_json(r#"{"x":{"k":1,"k":2}}"#).expect_err("nested duplicate key");
    assert!(
        error.message.contains("duplicate object key \"k\""),
        "{error}"
    );
    // Escaped and unescaped forms decode to the same key.
    let error = parse_json(r#"{"\u0061":1,"a":2}"#).expect_err("decoded duplicate key");
    assert!(
        error.message.contains("duplicate object key \"a\""),
        "{error}"
    );
}

#[test]
fn enforces_nesting_depth_limit() {
    let ok = format!(
        "{}{}",
        "[".repeat(MAX_JSON_DEPTH),
        "]".repeat(MAX_JSON_DEPTH)
    );
    let value = parse_json(&ok).expect("depth 128 is allowed");
    assert_eq!(
        to_canonical_text(&value).expect("canonical"),
        ok,
        "deep canonical roundtrip"
    );
    let too_deep = format!(
        "{}{}",
        "[".repeat(MAX_JSON_DEPTH + 1),
        "]".repeat(MAX_JSON_DEPTH + 1)
    );
    let error = parse_json(&too_deep).expect_err("depth 129 is rejected");
    assert!(error.message.contains("nesting depth"), "{error}");

    // Objects use the same depth budget.
    let mut object_ok = String::new();
    for _ in 0..MAX_JSON_DEPTH {
        object_ok.push_str("{\"a\":");
    }
    object_ok.push('1');
    for _ in 0..MAX_JSON_DEPTH {
        object_ok.push('}');
    }
    assert!(parse_json(&object_ok).is_ok());
    let mut object_deep = String::new();
    for _ in 0..=MAX_JSON_DEPTH {
        object_deep.push_str("{\"a\":");
    }
    object_deep.push('1');
    for _ in 0..=MAX_JSON_DEPTH {
        object_deep.push('}');
    }
    assert!(parse_json(&object_deep).is_err());
}

#[test]
fn enforces_string_and_number_limits() {
    let exact = "a".repeat(MAX_JSON_STRING_BYTES);
    let doc = format!("\"{exact}\"");
    let value = parse_json(&doc).expect("string at limit is accepted");
    assert_eq!(value.as_str().map(str::len), Some(MAX_JSON_STRING_BYTES));

    let too_long = "a".repeat(MAX_JSON_STRING_BYTES + 1);
    let doc = format!("\"{too_long}\"");
    let error = parse_json(&doc).expect_err("string over limit is rejected");
    assert!(error.message.contains("string exceeds"), "{error}");

    // Keys share the string limit.
    let key_doc = format!("{{\"{too_long}\":1}}");
    assert!(parse_json(&key_doc).is_err());

    // Escaped characters count after decoding.
    let escapes = "\\u0041".repeat(MAX_JSON_STRING_BYTES + 1);
    let doc = format!("\"{escapes}\"");
    assert!(parse_json(&doc).is_err());

    // Number tokens longer than the number limit are rejected.
    let number_ok = "1".repeat(MAX_JSON_NUMBER_BYTES);
    assert!(parse_json(&number_ok).is_ok());
    let number_too_long = "1".repeat(MAX_JSON_NUMBER_BYTES + 1);
    let error = parse_json(&number_too_long).expect_err("number over limit is rejected");
    assert!(error.message.contains("number token exceeds"), "{error}");
}

#[test]
fn enforces_node_and_input_limits() {
    let mut ok = String::from("[");
    for index in 0..(MAX_JSON_NODES - 1) {
        if index > 0 {
            ok.push(',');
        }
        ok.push('0');
    }
    ok.push(']');
    assert!(
        parse_json(&ok).is_ok(),
        "node count at the limit is accepted"
    );
    let mut too_many = ok;
    too_many.pop();
    too_many.push_str(",0]");
    let error = parse_json(&too_many).expect_err("node count over limit is rejected");
    assert!(error.message.contains("-node limit"), "{error}");

    let oversized = " ".repeat(MAX_JSON_INPUT_BYTES + 1);
    let error = parse_json(&oversized).expect_err("oversized input is rejected");
    assert!(error.message.contains("input exceeds"), "{error}");

    // The canonical encoder re-validates manually constructed values.
    let invalid_number = JsonValue::Number("01".to_string());
    let error = to_canonical_text(&invalid_number).expect_err("invalid number token");
    assert!(error.message.contains("invalid number token"), "{error}");
    let invalid_number = JsonValue::Number("1e".to_string());
    assert!(to_canonical_text(&invalid_number).is_err());
}

#[test]
fn value_accessors_and_error_display() {
    let value = parse_json(r#"{"b":true,"a":[null,"s",1.5]}"#).expect("valid");
    assert_eq!(value.kind(), "object");
    let Some(object) = value.as_object() else {
        panic!("object");
    };
    assert_eq!(object.len(), 2);
    assert_eq!(object.get("b").and_then(JsonValue::as_bool), Some(true));
    let Some(array) = object.get("a").and_then(JsonValue::as_array) else {
        panic!("array");
    };
    assert_eq!(array.len(), 3);
    assert_eq!(array.first().map(JsonValue::kind), Some("null"));
    assert_eq!(array.get(1).and_then(JsonValue::as_str), Some("s"));
    assert_eq!(array.get(2).and_then(JsonValue::as_number), Some("1.5"));
    assert_eq!(array.first().and_then(JsonValue::as_str), None);
    assert_eq!(value.as_array(), None);
    assert_eq!(JsonValue::Null.kind(), "null");
    assert_eq!(JsonValue::Bool(false).kind(), "bool");
    let error = parse_json("[1,]").expect_err("bad");
    assert!(error.to_string().contains("invalid JSON at byte"));
    assert!(!format!("{error}").is_empty());
}
