//! Library text codec helpers: nested def encoding, parsing and validation.
//!
//! Split out of `library.rs` in round 107; same code, own module.

use super::*;

impl std::fmt::Display for PrefabLibrary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "PrefabLibrary({} prefabs: {})",
            self.entries.len(),
            self.names().join(", ")
        )
    }
}

pub(super) fn unknown_prefab(name: &str) -> SceneError {
    SceneError::InvalidPrefab(format!("prefab {name:?} is not in the library"))
}

pub(super) fn parse_error(line: usize, message: impl Into<String>) -> SceneError {
    SceneError::Parse {
        line,
        message: message.into(),
    }
}

/// Validates everything about a nested definition that does not require the
/// surrounding library (structure, local parent ids, references' shape,
/// override ordering and limits).
pub(crate) fn validate_nested_def_local(def: &NestedPrefabDef) -> Result<(), SceneError> {
    validate_prefab_name(&def.name)?;
    validate_prefab_name(&def.base.name)?;
    if def.base.name != def.name {
        return Err(SceneError::InvalidPrefab(format!(
            "nested prefab definition name {:?} does not match its base prefab name {:?}",
            def.name, def.base.name
        )));
    }
    validate_structure(&def.base.entities)?;
    if def.instances.len() > MAX_NESTED_PREFAB_REFS {
        return Err(SceneError::LimitExceeded {
            what: "nested prefab refs",
            limit: MAX_NESTED_PREFAB_REFS,
        });
    }
    let base_len = def.base.entities.len();
    for (index, reference) in def.instances.iter().enumerate() {
        validate_prefab_name(&reference.prefab)?;
        if reference.prefab == def.name {
            return Err(SceneError::InvalidPrefab(format!(
                "nested prefab {:?} cannot reference itself",
                def.name
            )));
        }
        if reference.parent_local as usize >= base_len {
            return Err(SceneError::InvalidPrefab(format!(
                "nested prefab {:?} instance {index} parent local id {} does not exist in the base prefab with {base_len} entities",
                def.name, reference.parent_local
            )));
        }
        if let Some(transform) = &reference.root_local_override {
            transform.validate()?;
        }
        if reference.overrides.len() > MAX_PREFAB_OVERRIDES_PER_REF {
            return Err(SceneError::LimitExceeded {
                what: "prefab overrides",
                limit: MAX_PREFAB_OVERRIDES_PER_REF,
            });
        }
        let mut previous: Option<(u32, &str)> = None;
        for component_override in &reference.overrides {
            if let Some((previous_local, previous_component)) = previous {
                if (
                    component_override.local,
                    component_override.component.as_str(),
                ) <= (previous_local, previous_component)
                {
                    return Err(SceneError::InvalidPrefab(format!(
                        "nested prefab {:?} instance {index} overrides must be strictly ascending by (local id, component) with no duplicates",
                        def.name
                    )));
                }
            }
            previous = Some((
                component_override.local,
                component_override.component.as_str(),
            ));
            validate_component_name(&component_override.component)?;
            component_override.value.validate()?;
        }
    }
    Ok(())
}

pub(super) fn check_entry_order(
    previous: &mut Option<String>,
    name: &str,
    line: usize,
) -> Result<(), SceneError> {
    if let Some(previous) = previous {
        if previous == name {
            return Err(parse_error(line, format!("duplicate prefab name {name:?}")));
        }
        if name < previous.as_str() {
            return Err(parse_error(
                line,
                format!("prefab names must be in ascending order; {name:?} follows {previous:?}"),
            ));
        }
    }
    *previous = Some(name.to_owned());
    Ok(())
}

pub(super) fn encode_nested_def(def: &NestedPrefabDef, out: &mut String) {
    out.push_str("nested\n");
    out.push_str("name ");
    encode_escaped_string(&def.name, out);
    out.push('\n');
    out.push_str("base\n");
    def.base.encode_prefab_body(out);
    out.push_str("end\n");
    for reference in &def.instances {
        out.push_str("instance ");
        let _ = write!(out, "{} ", reference.parent_local);
        encode_escaped_string(&reference.prefab, out);
        out.push(' ');
        match &reference.root_local_override {
            None => out.push_str("none"),
            Some(transform) => match transform.to_component_value() {
                Ok(value) => encode_value(&value, out),
                Err(_) => out.push_str("none"),
            },
        }
        out.push('\n');
        for component_override in &reference.overrides {
            let _ = write!(
                out,
                "override {} {} ",
                component_override.local, component_override.component
            );
            encode_value(&component_override.value, out);
            out.push('\n');
        }
    }
    out.push_str("end\n");
}

pub(super) fn parse_nested_body(
    lines: &[&str],
    start: usize,
    block_line: usize,
) -> Result<(NestedPrefabDef, usize), SceneError> {
    let name_line_no = start + 1;
    let Some(name_line) = lines.get(start).copied() else {
        return Err(parse_error(name_line_no, "missing name line"));
    };
    let name_text = name_line
        .strip_prefix("name ")
        .ok_or_else(|| parse_error(name_line_no, "expected `name \"...\"`"))?;
    let name = parse_quoted_string_full(name_text, name_line_no)?;
    validate_prefab_name(&name).map_err(|error| parse_error(name_line_no, error.to_string()))?;
    let mut index = start + 1;
    let base_line_no = index + 1;
    if lines.get(index).copied() != Some("base") {
        return Err(parse_error(base_line_no, "expected `base`"));
    }
    index += 1;
    let (base_name, base_entities, next) =
        parse_prefab_body(lines, index, true).map_err(|error| match error {
            SceneError::Parse { .. } => error,
            other => parse_error(base_line_no + 1, other.to_string()),
        })?;
    let base = Prefab {
        name: base_name,
        entities: base_entities,
    };
    index = next;
    let mut instances: Vec<NestedPrefabRef> = Vec::new();
    let mut current: Option<NestedPrefabRef> = None;
    loop {
        if index >= lines.len() {
            return Err(parse_error(
                lines.len() + 1,
                "unterminated nested block (missing end)",
            ));
        }
        let line_no = index + 1;
        let line = lines[index];
        if line == "end" {
            index += 1;
            break;
        }
        if let Some(rest) = line.strip_prefix("instance ") {
            if let Some(reference) = current.take() {
                instances.push(reference);
            }
            if instances.len() >= MAX_NESTED_PREFAB_REFS {
                return Err(parse_error(
                    line_no,
                    format!(
                        "nested prefab ref count exceeds the limit of {MAX_NESTED_PREFAB_REFS}"
                    ),
                ));
            }
            current = Some(parse_instance_line(rest, line_no)?);
            index += 1;
            continue;
        }
        if let Some(rest) = line.strip_prefix("override ") {
            let Some(reference) = current.as_mut() else {
                return Err(parse_error(
                    line_no,
                    "override line before any instance line",
                ));
            };
            if reference.overrides.len() >= MAX_PREFAB_OVERRIDES_PER_REF {
                return Err(parse_error(
                    line_no,
                    format!("override count exceeds the limit of {MAX_PREFAB_OVERRIDES_PER_REF}"),
                ));
            }
            let component_override = parse_override_line(rest, line_no)?;
            if let Some(previous) = reference.overrides.last() {
                if (
                    component_override.local,
                    component_override.component.as_str(),
                ) <= (previous.local, previous.component.as_str())
                {
                    return Err(parse_error(
                        line_no,
                        "overrides must be strictly ascending by (local id, component) with no duplicates",
                    ));
                }
            }
            reference.overrides.push(component_override);
            index += 1;
            continue;
        }
        return Err(parse_error(
            line_no,
            format!("unknown field {line:?} in nested prefab block"),
        ));
    }
    if let Some(reference) = current.take() {
        instances.push(reference);
    }
    let def = NestedPrefabDef {
        name,
        base,
        instances,
    };
    validate_nested_def_local(&def).map_err(|error| match error {
        SceneError::InvalidPrefabName(invalid) => {
            parse_error(name_line_no, format!("invalid prefab name {invalid:?}"))
        }
        other => parse_error(block_line, other.to_string()),
    })?;
    Ok((def, index))
}

pub(super) fn parse_instance_line(rest: &str, line: usize) -> Result<NestedPrefabRef, SceneError> {
    let Some((parent_token, remainder)) = rest.split_once(' ') else {
        return Err(parse_error(
            line,
            "instance line needs a parent local id, a quoted prefab name and an override",
        ));
    };
    let raw_parent = parse_canonical_u64_token(parent_token, line, "instance parent local id")?;
    let parent_local = u32::try_from(raw_parent).map_err(|_| {
        parse_error(
            line,
            format!("instance parent local id {raw_parent} is outside u32 range"),
        )
    })?;
    let mut parser = ValueParser::new(remainder, line);
    let prefab = parser.parse_string()?;
    validate_prefab_name(&prefab).map_err(|error| parse_error(line, error.to_string()))?;
    let remaining = parser.rest();
    let Some(override_text) = remaining.strip_prefix(' ') else {
        return Err(parse_error(
            line,
            "instance line needs `none` or a transform value after the quoted prefab name",
        ));
    };
    let root_local_override = if override_text == "none" {
        None
    } else {
        if override_text.is_empty() {
            return Err(parse_error(
                line,
                "missing instance root transform override",
            ));
        }
        let value = parse_value_full(override_text, line)?;
        let transform = Transform::from_component_value(&value).map_err(|error| {
            parse_error(
                line,
                format!("invalid instance root transform override: {error}"),
            )
        })?;
        Some(transform)
    };
    Ok(NestedPrefabRef {
        parent_local,
        prefab,
        root_local_override,
        overrides: Vec::new(),
    })
}

pub(super) fn parse_override_line(
    rest: &str,
    line: usize,
) -> Result<PrefabComponentOverride, SceneError> {
    let Some((local_token, remainder)) = rest.split_once(' ') else {
        return Err(parse_error(
            line,
            "override line needs a local id, a component name and a value",
        ));
    };
    let raw_local = parse_canonical_u64_token(local_token, line, "override local id")?;
    let local = u32::try_from(raw_local).map_err(|_| {
        parse_error(
            line,
            format!("override local id {raw_local} is outside u32 range"),
        )
    })?;
    let Some((component, value_text)) = remainder.split_once(' ') else {
        return Err(parse_error(
            line,
            "override line needs a component name and a value",
        ));
    };
    validate_component_name(component)
        .map_err(|_| parse_error(line, format!("invalid component name {component:?}")))?;
    if value_text.is_empty() {
        return Err(parse_error(line, "missing override value"));
    }
    let value = parse_value_full(value_text, line)?;
    Ok(PrefabComponentOverride {
        local,
        component: component.to_owned(),
        value,
    })
}
