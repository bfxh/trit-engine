//! IK text parsing helpers.
//!
//! Split out of `ik.rs` in round 107; same code, own module.

use super::*;

pub(super) fn ensure_entity(
    scene: &Scene,
    chain: &IkChain,
    entity: EntityId,
    role: &str,
) -> Result<(), AnimError> {
    if scene.contains(entity) {
        Ok(())
    } else {
        Err(AnimError::InvalidIk(format!(
            "chain {:?}: {role} entity {entity} does not exist in the scene",
            chain.name
        )))
    }
}

pub(super) fn is_ancestor_or_self(scene: &Scene, ancestor: EntityId, node: EntityId) -> bool {
    let mut current = Some(node);
    for _ in 0..=scene.len() {
        match current {
            Some(id) if id == ancestor => return true,
            Some(id) => current = scene.parent(id),
            None => return false,
        }
    }
    false
}

pub(super) fn take_line<'a>(
    lines: &[&'a str],
    index: &mut usize,
    chain_line: usize,
) -> Result<(usize, &'a str), AnimError> {
    if *index >= lines.len() {
        return Err(parse_error(
            chain_line,
            "unterminated chain block (missing end)",
        ));
    }
    let line_no = *index + 1;
    let line = lines[*index];
    *index += 1;
    Ok((line_no, line))
}

pub(super) fn starts_with_keyword(line: &str, keyword: &str) -> bool {
    line.strip_prefix(keyword)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
}

pub(super) fn take_tokens<'a>(
    lines: &[&'a str],
    index: &mut usize,
    chain_line: usize,
    keyword: &str,
) -> Result<(usize, Vec<&'a str>), AnimError> {
    let (line_no, line) = take_line(lines, index, chain_line)?;
    if !starts_with_keyword(line, keyword) {
        return Err(parse_error(
            line_no,
            format!("expected `{keyword}`, found {line:?}"),
        ));
    }
    let tokens = split_tokens(line, line_no)?;
    Ok((line_no, tokens))
}

pub(super) fn parse_entity_field(
    lines: &[&str],
    index: &mut usize,
    keyword: &str,
    chain_line: usize,
) -> Result<EntityId, AnimError> {
    let (line_no, tokens) = take_tokens(lines, index, chain_line, keyword)?;
    if tokens.len() != 2 {
        return Err(parse_error(
            line_no,
            format!("{keyword} line needs exactly `<entity>`"),
        ));
    }
    parse_entity_token(tokens[1], line_no, keyword)
}

pub(super) fn parse_pole_field(
    lines: &[&str],
    index: &mut usize,
    chain_line: usize,
) -> Result<Option<EntityId>, AnimError> {
    let (line_no, tokens) = take_tokens(lines, index, chain_line, "pole")?;
    if tokens.len() != 2 {
        return Err(parse_error(
            line_no,
            "pole line needs exactly `none` or `<entity>`",
        ));
    }
    if tokens[1] == "none" {
        Ok(None)
    } else {
        parse_entity_token(tokens[1], line_no, "pole").map(Some)
    }
}

pub(super) fn parse_f32_field(
    lines: &[&str],
    index: &mut usize,
    keyword: &str,
    chain_line: usize,
) -> Result<f32, AnimError> {
    let (line_no, tokens) = take_tokens(lines, index, chain_line, keyword)?;
    if tokens.len() != 2 {
        return Err(parse_error(
            line_no,
            format!("{keyword} line needs exactly one value"),
        ));
    }
    parse_canonical_f32(tokens[1], line_no, keyword)
}

pub(super) fn parse_iterations_field(
    lines: &[&str],
    index: &mut usize,
    chain_line: usize,
) -> Result<u16, AnimError> {
    let (line_no, tokens) = take_tokens(lines, index, chain_line, "iterations")?;
    if tokens.len() != 2 {
        return Err(parse_error(
            line_no,
            "iterations line needs exactly one value",
        ));
    }
    let value = parse_canonical_u64(tokens[1], line_no, "iterations")?;
    if !(u64::from(MIN_IK_ITERATIONS)..=u64::from(MAX_IK_ITERATIONS)).contains(&value) {
        return Err(parse_error(
            line_no,
            format!("iterations {value} must be in {MIN_IK_ITERATIONS}..={MAX_IK_ITERATIONS}"),
        ));
    }
    u16::try_from(value).map_err(|_| parse_error(line_no, "iterations is out of range"))
}

pub(super) fn parse_tolerance_field(
    lines: &[&str],
    index: &mut usize,
    chain_line: usize,
) -> Result<u32, AnimError> {
    let (line_no, tokens) = take_tokens(lines, index, chain_line, "tolerance_mm")?;
    if tokens.len() != 2 {
        return Err(parse_error(
            line_no,
            "tolerance_mm line needs exactly one value",
        ));
    }
    let value =
        parse_canonical_bounded_u64(tokens[1], line_no, "tolerance_mm", u64::from(u32::MAX))?;
    u32::try_from(value).map_err(|_| parse_error(line_no, "tolerance_mm is out of range"))
}

pub(super) fn parse_joints_field(
    lines: &[&str],
    index: &mut usize,
    chain_line: usize,
) -> Result<Vec<EntityId>, AnimError> {
    let (line_no, tokens) = take_tokens(lines, index, chain_line, "joints")?;
    let count = tokens.len() - 1;
    if count > MAX_IK_JOINTS_PER_CHAIN {
        return Err(parse_error(
            line_no,
            format!("joints count {count} exceeds the limit of {MAX_IK_JOINTS_PER_CHAIN}"),
        ));
    }
    let mut joints = Vec::with_capacity(count);
    for token in &tokens[1..] {
        joints.push(parse_entity_token(token, line_no, "joint")?);
    }
    Ok(joints)
}
