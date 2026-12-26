//! Text encoding/decoding of animation graphs.
//!
//! Split out of `graph.rs` in round 107; same code, own module.

use super::*;

// ---------------------------------------------------------------------------
// Text codec
// ---------------------------------------------------------------------------

pub(super) fn encode_graph_tree(tree: &BlendTree, out: &mut String) {
    match tree {
        BlendTree::Clip { clip, loop_mode } => {
            out.push_str("tree clip ");
            push_escaped_string(clip, out);
            let _ = writeln!(out, " {}", loop_mode.token());
        }
        BlendTree::Blend { children } => {
            let _ = writeln!(out, "tree blend {}", children.len());
            for child in children {
                let _ = writeln!(out, "child {}", child.weight_q16);
                encode_graph_tree(&child.tree, out);
            }
        }
        BlendTree::Blend1D { parameter, points } => {
            out.push_str("tree blend1d ");
            push_escaped_string(parameter, out);
            let _ = writeln!(out, " {}", points.len());
            for point in points {
                let _ = writeln!(out, "point {}", canonical_f64(point.at));
                encode_graph_tree(&point.tree, out);
            }
        }
        BlendTree::Blend2D {
            x_parameter,
            y_parameter,
            points,
        } => {
            out.push_str("tree blend2d ");
            push_escaped_string(x_parameter, out);
            out.push(' ');
            push_escaped_string(y_parameter, out);
            let _ = writeln!(out, " {}", points.len());
            for point in points {
                let _ = writeln!(
                    out,
                    "point2d {} {}",
                    canonical_f64(point.x),
                    canonical_f64(point.y)
                );
                encode_graph_tree(&point.tree, out);
            }
        }
    }
}

pub(super) fn parse_graph_tree(
    lines: &[&str],
    index: &mut usize,
    depth: usize,
    nodes: &mut usize,
) -> Result<BlendTree, AnimError> {
    if *index >= lines.len() {
        return Err(parse_error(
            lines.len().max(1),
            "unexpected end of document while reading a blend tree",
        ));
    }
    let line_no = *index + 1;
    let tokens = split_tokens(lines[*index], line_no)?;
    if tokens.len() < 2 || tokens[0] != "tree" {
        return Err(parse_error(line_no, "expected `tree <kind> ...`"));
    }
    if depth > MAX_BLEND_DEPTH {
        return Err(parse_error(
            line_no,
            format!("blend tree depth exceeds the limit of {MAX_BLEND_DEPTH}"),
        ));
    }
    *nodes += 1;
    if *nodes > MAX_BLEND_NODES {
        return Err(parse_error(
            line_no,
            format!("blend tree node count exceeds the limit of {MAX_BLEND_NODES}"),
        ));
    }
    let kind = tokens[1];
    *index += 1;
    match kind {
        "clip" => {
            if tokens.len() != 4 {
                return Err(parse_error(line_no, "tree clip needs `\"<clip>\" <loop>`"));
            }
            let clip = parse_name_token(tokens[2], line_no, "clip name")?;
            let loop_mode = parse_loop_mode_token(tokens[3], line_no)?;
            Ok(BlendTree::Clip { clip, loop_mode })
        }
        "blend" => {
            if tokens.len() != 3 {
                return Err(parse_error(line_no, "tree blend needs `<child_count>`"));
            }
            let count = parse_canonical_bounded_u64(
                tokens[2],
                line_no,
                "child count",
                MAX_BLEND_CHILDREN as u64,
            )? as usize;
            if count < 2 {
                return Err(parse_error(line_no, "tree blend needs at least 2 children"));
            }
            let mut children = Vec::with_capacity(count);
            for _ in 0..count {
                let (child_line, child_tokens) = take_tokens_line(lines, index)?;
                if child_tokens.len() != 2 || child_tokens[0] != "child" {
                    return Err(parse_error(child_line, "expected `child <weight_q16>`"));
                }
                let weight_q16 = parse_canonical_i32(child_tokens[1], child_line, "weight_q16")?;
                if weight_q16 < 0 {
                    return Err(parse_error(
                        child_line,
                        format!("blend child weight_q16 must be non-negative, got {weight_q16}"),
                    ));
                }
                let tree = parse_graph_tree(lines, index, depth + 1, nodes)?;
                children.push(BlendChild::new(weight_q16, tree));
            }
            Ok(BlendTree::Blend { children })
        }
        "blend1d" => {
            if tokens.len() != 4 {
                return Err(parse_error(
                    line_no,
                    "tree blend1d needs `\"<parameter>\" <point_count>`",
                ));
            }
            let parameter = parse_name_token(tokens[2], line_no, "parameter name")?;
            let count = parse_canonical_bounded_u64(
                tokens[3],
                line_no,
                "point count",
                MAX_BLEND_POINTS as u64,
            )? as usize;
            if count == 0 {
                return Err(parse_error(
                    line_no,
                    "tree blend1d needs at least one point",
                ));
            }
            let mut points = Vec::with_capacity(count);
            for _ in 0..count {
                let (point_line, point_tokens) = take_tokens_line(lines, index)?;
                if point_tokens.len() != 2 || point_tokens[0] != "point" {
                    return Err(parse_error(point_line, "expected `point <at>`"));
                }
                let at = parse_canonical_f64(point_tokens[1], point_line, "point value")?;
                let tree = parse_graph_tree(lines, index, depth + 1, nodes)?;
                points.push(BlendPoint::new(at, tree));
            }
            Ok(BlendTree::Blend1D { parameter, points })
        }
        "blend2d" => {
            if tokens.len() != 5 {
                return Err(parse_error(
                    line_no,
                    "tree blend2d needs `\"<x_parameter>\" \"<y_parameter>\" <point_count>`",
                ));
            }
            let x_parameter = parse_name_token(tokens[2], line_no, "parameter name")?;
            let y_parameter = parse_name_token(tokens[3], line_no, "parameter name")?;
            let count = parse_canonical_bounded_u64(
                tokens[4],
                line_no,
                "point count",
                MAX_BLEND_2D_POINTS as u64,
            )? as usize;
            if count == 0 {
                return Err(parse_error(
                    line_no,
                    "tree blend2d needs at least one point",
                ));
            }
            let mut points = Vec::with_capacity(count);
            for _ in 0..count {
                let (point_line, point_tokens) = take_tokens_line(lines, index)?;
                if point_tokens.len() != 3 || point_tokens[0] != "point2d" {
                    return Err(parse_error(point_line, "expected `point2d <x> <y>`"));
                }
                let x = parse_canonical_f64(point_tokens[1], point_line, "point x")?;
                let y = parse_canonical_f64(point_tokens[2], point_line, "point y")?;
                let tree = parse_graph_tree(lines, index, depth + 1, nodes)?;
                points.push(BlendPoint2D::new(x, y, tree));
            }
            Ok(BlendTree::Blend2D {
                x_parameter,
                y_parameter,
                points,
            })
        }
        other => Err(parse_error(
            line_no,
            format!("unknown tree node kind {other:?}"),
        )),
    }
}

impl AnimationGraph {
    /// Serializes the graph deterministically as `trit-anim-graph 1` text.
    ///
    /// Clips, parameters and state machines are written in ascending name
    /// order and layers in registration order; the output always ends with a
    /// newline. This method cannot fail; use [`AnimationGraph::try_to_text`]
    /// to enforce [`MAX_GRAPH_TEXT_BYTES`].
    #[must_use]
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        out.push_str(GRAPH_HEADER);
        out.push('\n');
        for clip in self.clips.values() {
            out.push_str("clip_begin\n");
            out.push_str(&clip.to_text());
            out.push_str("clip_end\n");
        }
        for (name, value) in &self.parameters {
            encode_parameter_line(name, *value, &mut out);
        }
        for layer in &self.layers {
            out.push_str("layer ");
            push_escaped_string(&layer.name, &mut out);
            let _ = write!(out, " {} {} ", layer.weight_q16, layer.speed_q16);
            match &layer.source {
                GraphLayerSource::Tree(tree) => {
                    out.push_str("tree\n");
                    encode_graph_tree(tree, &mut out);
                }
                GraphLayerSource::StateMachine(machine) => {
                    out.push_str("machine ");
                    push_escaped_string(machine, &mut out);
                    out.push('\n');
                }
            }
        }
        for (name, definition) in &self.state_machines {
            out.push_str("machine ");
            push_escaped_string(name, &mut out);
            out.push('\n');
            encode_machine_def_body(definition, &mut out);
            out.push_str("end\n");
        }
        out
    }

    /// Like [`AnimationGraph::to_text`], but rejects output larger than
    /// [`MAX_GRAPH_TEXT_BYTES`].
    pub fn try_to_text(&self) -> Result<String, AnimError> {
        let text = self.to_text();
        if text.len() > MAX_GRAPH_TEXT_BYTES {
            return Err(AnimError::TextTooLarge {
                bytes: text.len(),
                limit: MAX_GRAPH_TEXT_BYTES,
            });
        }
        Ok(text)
    }

    /// Parses `trit-anim-graph 1` text strictly.
    ///
    /// See the module documentation for the grammar and every checked rule.
    /// Failures report a 1-based line number, or `0` for the final
    /// cross-reference validation, and never return a partial graph.
    pub fn from_text(text: &str) -> Result<AnimationGraph, AnimError> {
        let lines = document_lines_with_limit(text, MAX_GRAPH_TEXT_BYTES)?;
        if lines.first().copied() != Some(GRAPH_HEADER) {
            return Err(parse_error(1, format!("expected header {GRAPH_HEADER:?}")));
        }
        let mut graph = AnimationGraph::new();
        let mut index = 1usize;

        // Clips.
        while lines.get(index).copied() == Some("clip_begin") {
            let begin_line = index + 1;
            let clip = parse_clip_block(&lines, &mut index)?;
            if graph.clips.len() >= MAX_GRAPH_CLIPS {
                return Err(parse_error(
                    begin_line,
                    format!("clip count exceeds the limit of {MAX_GRAPH_CLIPS}"),
                ));
            }
            if let Some(previous) = graph.clips.keys().next_back() {
                if clip.name() <= previous.as_str() {
                    return Err(parse_error(
                        begin_line,
                        "clips must be written in strictly ascending name order",
                    ));
                }
            }
            graph.clips.insert(clip.name().to_owned(), clip);
        }

        // Parameters.
        while let Some(line) = lines.get(index).copied() {
            if !line.starts_with("parameter ") {
                break;
            }
            let line_no = index + 1;
            let (name, value) = parse_parameter_line(line, line_no)?;
            if graph.parameters.len() >= MAX_PARAMETERS {
                return Err(parse_error(
                    line_no,
                    format!("parameter count exceeds the limit of {MAX_PARAMETERS}"),
                ));
            }
            if let Some(previous) = graph.parameters.keys().next_back() {
                if name <= *previous {
                    return Err(parse_error(
                        line_no,
                        "parameters must be written in strictly ascending name order",
                    ));
                }
            }
            graph.parameters.insert(name, value);
            index += 1;
        }

        // Layers.
        while let Some(line) = lines.get(index).copied() {
            if !line.starts_with("layer ") {
                break;
            }
            let layer_line = index + 1;
            let tokens = split_tokens(line, layer_line)?;
            if tokens.len() != 5 && tokens.len() != 6 {
                return Err(parse_error(
                    layer_line,
                    "layer line needs `layer \"<name>\" <weight_q16> <speed_q16> tree|machine ...`",
                ));
            }
            if tokens.first().copied() != Some("layer") {
                return Err(parse_error(layer_line, "expected `layer`"));
            }
            let name = parse_name_token(tokens[1], layer_line, "layer name")?;
            let weight_q16 = parse_canonical_i32(tokens[2], layer_line, "weight_q16")?;
            let speed_q16 = parse_canonical_i32(tokens[3], layer_line, "speed_q16")?;
            index += 1;
            let source = match tokens[4] {
                "tree" => {
                    if tokens.len() != 5 {
                        return Err(parse_error(
                            layer_line,
                            "tree layer line has trailing tokens",
                        ));
                    }
                    let mut nodes = 0usize;
                    let tree = parse_graph_tree(&lines, &mut index, 1, &mut nodes)?;
                    tree.validate()
                        .map_err(|error| parse_error(layer_line, error.to_string()))?;
                    GraphLayerSource::Tree(tree)
                }
                "machine" => {
                    if tokens.len() != 6 {
                        return Err(parse_error(
                            layer_line,
                            "machine layer line needs `machine \"<machine name>\"`",
                        ));
                    }
                    let machine = parse_name_token(tokens[5], layer_line, "state machine name")?;
                    GraphLayerSource::StateMachine(machine)
                }
                other => {
                    return Err(parse_error(
                        layer_line,
                        format!("unknown layer source {other:?} (expected tree or machine)"),
                    ));
                }
            };
            graph
                .add_layer(AnimationGraphLayer {
                    name,
                    weight_q16,
                    speed_q16,
                    source,
                })
                .map_err(|error| parse_error(layer_line, error.to_string()))?;
        }

        // State machines.
        let mut last_machine: Option<String> = None;
        while index < lines.len() {
            let block_line = index + 1;
            let line = lines[index];
            if !(line == "machine" || line.starts_with("machine ")) {
                return Err(parse_error(
                    block_line,
                    format!("expected `machine \"<name>\"`, found {line:?}"),
                ));
            }
            let (name, definition) = parse_machine_def_block(&lines, &mut index)?;
            if let Some(previous) = &last_machine {
                if name <= *previous {
                    return Err(parse_error(
                        block_line,
                        "state machines must be written in strictly ascending name order",
                    ));
                }
            }
            if graph.state_machines.len() >= MAX_GRAPH_MACHINES {
                return Err(parse_error(
                    block_line,
                    format!("state machine count exceeds the limit of {MAX_GRAPH_MACHINES}"),
                ));
            }
            last_machine = Some(name.clone());
            graph
                .add_state_machine(&name, definition)
                .map_err(|error| parse_error(block_line, error.to_string()))?;
        }

        graph
            .validate()
            .map_err(|error| parse_error(0, error.to_string()))?;
        Ok(graph)
    }
}
