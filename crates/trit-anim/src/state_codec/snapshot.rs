//! Layer snapshot encode / parse helpers.
//!
//! Split out of `state_codec.rs` in round 107; same code, own module.

use super::*;

// ---------------------------------------------------------------------------
// Full state machine text
// ---------------------------------------------------------------------------

pub(super) fn encode_layer_snapshot(kind: &str, layer: &PlayerLayerSnapshot, out: &mut String) {
    let _ = writeln!(
        out,
        "layer {kind} {} {} {} {} {}",
        layer.loop_mode.token(),
        layer.speed_q16,
        layer.position_ns,
        bool_token(layer.include_start),
        bool_token(layer.frozen)
    );
    out.push_str("clip_begin\n");
    out.push_str(&layer.clip.to_text());
    out.push_str("clip_end\n");
}

pub(super) fn parse_layer_snapshot(
    lines: &[&str],
    index: &mut usize,
    kind: &str,
) -> Result<(usize, PlayerLayerSnapshot), AnimError> {
    let (line_no, tokens) = take_tokens_line(lines, index)?;
    if tokens.len() != 7 || tokens[0] != "layer" || tokens[1] != kind {
        return Err(parse_error(
            line_no,
            format!(
                "expected `layer {kind} <loop> <speed_q16> <position_ns> <include_start> <frozen>`"
            ),
        ));
    }
    let loop_mode = parse_loop_mode_token(tokens[2], line_no)?;
    let speed_q16 = parse_canonical_i32(tokens[3], line_no, "speed_q16")?;
    if speed_q16 <= 0 {
        return Err(parse_error(
            line_no,
            format!("speed_q16 must be positive, got {speed_q16}"),
        ));
    }
    let position_ns = parse_canonical_u64(tokens[4], line_no, "position_ns")?;
    let include_start = parse_canonical_bool(tokens[5], line_no, "include_start")?;
    let frozen = parse_canonical_bool(tokens[6], line_no, "frozen")?;
    if lines.get(*index).copied() != Some("clip_begin") {
        return Err(parse_error(
            line_no,
            "layer line must be followed by a clip_begin ... clip_end snapshot",
        ));
    }
    let clip = parse_clip_block(lines, index)?;
    let duration = clip.duration_ns();
    match loop_mode {
        LoopMode::Once => {
            if position_ns > duration {
                return Err(parse_error(
                    line_no,
                    format!(
                        "once layer position {position_ns} ns exceeds clip duration {duration} ns"
                    ),
                ));
            }
            let expected_frozen = position_ns >= duration;
            if frozen != expected_frozen {
                return Err(parse_error(
                    line_no,
                    "once layer frozen flag does not match its position",
                ));
            }
        }
        LoopMode::Loop | LoopMode::PingPong => {
            if frozen {
                return Err(parse_error(line_no, "looping layer cannot be frozen"));
            }
        }
    }
    if include_start && position_ns != 0 {
        return Err(parse_error(
            line_no,
            "include_start is only valid at position 0",
        ));
    }
    Ok((
        line_no,
        PlayerLayerSnapshot {
            clip,
            loop_mode,
            speed_q16,
            position_ns,
            include_start,
            frozen,
        },
    ))
}
