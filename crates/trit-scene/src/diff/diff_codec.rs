//! Op text encoding / parsing and token validators.
//!
//! Split out of `diff.rs` in round 107; same code, own module.

use super::*;

pub(super) fn write_op(op: &SceneOp, out: &mut String) {
    match op {
        SceneOp::Spawn { entity } => {
            let _ = writeln!(out, "spawn {entity}");
        }
        SceneOp::Despawn { entity } => {
            let _ = writeln!(out, "despawn {entity}");
        }
        SceneOp::AddComponent {
            entity,
            name,
            value,
        } => {
            let _ = write!(out, "add_component {entity} {name} ");
            encode_value(value, out);
            out.push('\n');
        }
        SceneOp::ModifyComponent {
            entity,
            name,
            value,
        } => {
            let _ = write!(out, "modify_component {entity} {name} ");
            encode_value(value, out);
            out.push('\n');
        }
        SceneOp::RemoveComponent { entity, name } => {
            let _ = writeln!(out, "remove_component {entity} {name}");
        }
        SceneOp::Reparent { entity, parent } => match parent {
            Some(parent) => {
                let _ = writeln!(out, "reparent {entity} {parent}");
            }
            None => {
                let _ = writeln!(out, "reparent {entity} none");
            }
        },
        SceneOp::SetChildren { entity, children } => {
            let _ = write!(out, "set_children {entity}");
            for child in children {
                let _ = write!(out, " {child}");
            }
            out.push('\n');
        }
        SceneOp::SetNextId { next_id } => {
            let _ = writeln!(out, "next_id {next_id}");
        }
    }
}

pub(super) fn parse_entity_token(
    token: &str,
    line: usize,
    what: &str,
) -> Result<EntityId, SceneError> {
    let raw = parse_canonical_u64_token(token, line, what)?;
    EntityId::new(raw).ok_or_else(|| parse_error(line, format!("{what} must be non-zero")))
}

pub(super) fn check_component_name(name: &str, line: usize) -> Result<(), SceneError> {
    validate_component_name(name)
        .map_err(|_| parse_error(line, format!("invalid component name {name:?}")))
}

pub(super) fn parse_op(line_text: &str, line: usize) -> Result<SceneOp, SceneError> {
    if let Some(rest) = line_text.strip_prefix("spawn ") {
        if rest.contains(' ') {
            return Err(parse_error(line, "unexpected fields after entity id"));
        }
        let entity = parse_entity_token(rest, line, "spawn entity")?;
        return Ok(SceneOp::Spawn { entity });
    }
    if let Some(rest) = line_text.strip_prefix("despawn ") {
        if rest.contains(' ') {
            return Err(parse_error(line, "unexpected fields after entity id"));
        }
        let entity = parse_entity_token(rest, line, "despawn entity")?;
        return Ok(SceneOp::Despawn { entity });
    }
    if let Some(rest) = line_text.strip_prefix("add_component ") {
        return parse_component_set(rest, line, false);
    }
    if let Some(rest) = line_text.strip_prefix("modify_component ") {
        return parse_component_set(rest, line, true);
    }
    if let Some(rest) = line_text.strip_prefix("remove_component ") {
        let Some((entity_token, name)) = rest.split_once(' ') else {
            return Err(parse_error(
                line,
                "remove_component needs an entity id and a component name",
            ));
        };
        let entity = parse_entity_token(entity_token, line, "component entity")?;
        if name.contains(' ') {
            return Err(parse_error(line, "unexpected fields after component name"));
        }
        check_component_name(name, line)?;
        return Ok(SceneOp::RemoveComponent {
            entity,
            name: name.to_owned(),
        });
    }
    if let Some(rest) = line_text.strip_prefix("reparent ") {
        let Some((entity_token, parent_token)) = rest.split_once(' ') else {
            return Err(parse_error(
                line,
                "reparent needs an entity id and `none` or a parent id",
            ));
        };
        let entity = parse_entity_token(entity_token, line, "reparent entity")?;
        if parent_token.contains(' ') {
            return Err(parse_error(line, "unexpected fields after parent"));
        }
        let parent = if parent_token == "none" {
            None
        } else {
            Some(parse_entity_token(parent_token, line, "reparent parent")?)
        };
        return Ok(SceneOp::Reparent { entity, parent });
    }
    if let Some(rest) = line_text.strip_prefix("set_children ") {
        return parse_set_children(rest, line);
    }
    if let Some(rest) = line_text.strip_prefix("next_id ") {
        if rest.contains(' ') {
            return Err(parse_error(line, "unexpected fields after next_id"));
        }
        let next_id = parse_canonical_u64_token(rest, line, "next_id")?;
        if next_id == 0 {
            return Err(parse_error(line, "next_id must be non-zero"));
        }
        return Ok(SceneOp::SetNextId { next_id });
    }
    Err(parse_error(
        line,
        format!("unknown diff operation {line_text:?}"),
    ))
}

pub(super) fn parse_component_set(
    rest: &str,
    line: usize,
    modify: bool,
) -> Result<SceneOp, SceneError> {
    let Some((entity_token, rest)) = rest.split_once(' ') else {
        return Err(parse_error(
            line,
            "component operation needs an entity id, a component name and a value",
        ));
    };
    let entity = parse_entity_token(entity_token, line, "component entity")?;
    let Some((name, value_text)) = rest.split_once(' ') else {
        return Err(parse_error(line, "component line needs a name and a value"));
    };
    check_component_name(name, line)?;
    if value_text.is_empty() {
        return Err(parse_error(line, "missing component value"));
    }
    let value = parse_value_full(value_text, line)?;
    if modify {
        Ok(SceneOp::ModifyComponent {
            entity,
            name: name.to_owned(),
            value,
        })
    } else {
        Ok(SceneOp::AddComponent {
            entity,
            name: name.to_owned(),
            value,
        })
    }
}

pub(super) fn parse_set_children(rest: &str, line: usize) -> Result<SceneOp, SceneError> {
    let (entity_token, children_text) = match rest.split_once(' ') {
        Some((entity_token, children_text)) => (entity_token, Some(children_text)),
        None => (rest, None),
    };
    let entity = parse_entity_token(entity_token, line, "set_children entity")?;
    let mut children = Vec::new();
    if let Some(children_text) = children_text {
        if children_text.is_empty() {
            return Err(parse_error(
                line,
                "trailing space after set_children entity id",
            ));
        }
        for token in children_text.split(' ') {
            if token.is_empty() {
                return Err(parse_error(line, "empty child id (repeated space?)"));
            }
            let child = parse_entity_token(token, line, "child id")?;
            if children.contains(&child) {
                return Err(parse_error(line, format!("duplicate child id {child}")));
            }
            children.push(child);
        }
    }
    Ok(SceneOp::SetChildren { entity, children })
}
