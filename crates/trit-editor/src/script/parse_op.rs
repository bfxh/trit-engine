//! Parsing of a single script op line.
//!
//! Split out of `script.rs` in round 107; same code, own module.

use super::*;

pub(super) fn parse_op(tokens: &[String], line: usize) -> Result<ScriptOp, ScriptError> {
    let keyword = tokens[0].as_str();
    let args = &tokens[1..];
    let expect = |text: &str| {
        parse_error(
            line,
            format!("{keyword} expects {text} (found {} arguments)", args.len()),
        )
    };
    match keyword {
        "spawn" => {
            if args.len() != 3 {
                return Err(expect("<name|none|\"text\"> <parent|none|id> <transform|none|value>"));
            }
            let name = parse_optional_text(&args[0], line, "spawn name")?;
            let parent = parse_optional_entity(&args[1], line, "spawn parent")?;
            let transform = parse_optional_transform(&args[2], line, "spawn transform")?;
            Ok(ScriptOp::Command {
                line,
                command: ScriptCommand::Spawn {
                    name,
                    parent,
                    transform,
                },
            })
        }
        "spawn-rich" => {
            if args.len() < 3 {
                return Err(expect(
                    "<name|none|\"text\"> <parent|none|id> <transform|none|value> [<component> <value>]...",
                ));
            }
            let name = parse_optional_text(&args[0], line, "spawn-rich name")?;
            let parent = parse_optional_entity(&args[1], line, "spawn-rich parent")?;
            let transform = parse_optional_transform(&args[2], line, "spawn-rich transform")?;
            let components = parse_component_pairs(&args[3..], line)?;
            Ok(ScriptOp::Command {
                line,
                command: ScriptCommand::SpawnRich {
                    name,
                    parent,
                    transform,
                    components,
                },
            })
        }
        "despawn" => {
            if args.len() != 1 {
                return Err(expect("<entity>"));
            }
            let entity = parse_entity_token(&args[0], line, "entity")?;
            Ok(ScriptOp::Command {
                line,
                command: ScriptCommand::Despawn { entity },
            })
        }
        "set-parent" => {
            if args.len() != 2 {
                return Err(expect("<entity> <parent|none|id>"));
            }
            let entity = parse_entity_token(&args[0], line, "entity")?;
            let parent = parse_optional_entity(&args[1], line, "parent")?;
            Ok(ScriptOp::Command {
                line,
                command: ScriptCommand::SetParent { entity, parent },
            })
        }
        "set-transform" => {
            if args.len() != 2 {
                return Err(expect("<entity> <transform>"));
            }
            let entity = parse_entity_token(&args[0], line, "entity")?;
            if args[1] == "none" {
                return Err(parse_error(line, "set-transform needs a transform value, not none"));
            }
            let transform = parse_transform_token(&args[1], line, "transform")?;
            Ok(ScriptOp::Command {
                line,
                command: ScriptCommand::SetTransform { entity, transform },
            })
        }
        "set-name" => {
            if args.len() != 2 {
                return Err(expect("<entity> \"text\""));
            }
            let entity = parse_entity_token(&args[0], line, "entity")?;
            let name = parse_required_text(&args[1], line, "set-name name")?;
            Ok(ScriptOp::Command {
                line,
                command: ScriptCommand::SetName { entity, name },
            })
        }
        "set-visible" => {
            if args.len() != 2 {
                return Err(expect("<entity> true|false"));
            }
            let entity = parse_entity_token(&args[0], line, "entity")?;
            let visible = parse_bool_token(&args[1], line)?;
            Ok(ScriptOp::Command {
                line,
                command: ScriptCommand::SetVisible { entity, visible },
            })
        }
        "set-component" => {
            if args.len() != 3 {
                return Err(expect("<entity> <component> <value>"));
            }
            let entity = parse_entity_token(&args[0], line, "entity")?;
            let name = parse_component_name_token(&args[1], line)?;
            let value = parse_component_value_token(&args[2], line)?;
            Ok(ScriptOp::Command {
                line,
                command: ScriptCommand::SetComponent {
                    entity,
                    name,
                    value,
                },
            })
        }
        "set-components" => {
            if args.is_empty() {
                return Err(expect("<entity> [<component> <value>]..."));
            }
            let entity = parse_entity_token(&args[0], line, "entity")?;
            let values = parse_component_pairs(&args[1..], line)?;
            Ok(ScriptOp::Command {
                line,
                command: ScriptCommand::SetComponents { entity, values },
            })
        }
        "remove-component" => {
            if args.len() != 2 {
                return Err(expect("<entity> <component>"));
            }
            let entity = parse_entity_token(&args[0], line, "entity")?;
            let name = parse_component_name_token(&args[1], line)?;
            Ok(ScriptOp::Command {
                line,
                command: ScriptCommand::RemoveComponent { entity, name },
            })
        }
        "remove-components" => {
            if args.is_empty() {
                return Err(expect("<entity> [<component>]..."));
            }
            let entity = parse_entity_token(&args[0], line, "entity")?;
            let mut names = Vec::with_capacity(args.len() - 1);
            let mut seen: BTreeSet<String> = BTreeSet::new();
            for token in &args[1..] {
                let name = parse_component_name_token(token, line)?;
                if !seen.insert(name.clone()) {
                    return Err(parse_error(
                        line,
                        format!("duplicate component name {name:?}"),
                    ));
                }
                names.push(name);
            }
            Ok(ScriptOp::Command {
                line,
                command: ScriptCommand::RemoveComponents { entity, names },
            })
        }
        "instantiate-library" => {
            if args.len() != 3 {
                return Err(expect("\"prefab\" <parent|none|id> <transform|none|value>"));
            }
            let prefab = parse_required_text(&args[0], line, "prefab name")?;
            let parent = parse_optional_entity(&args[1], line, "parent")?;
            let root_local_override = parse_optional_transform(&args[2], line, "transform")?;
            Ok(ScriptOp::Command {
                line,
                command: ScriptCommand::InstantiateLibrary {
                    prefab,
                    parent,
                    root_local_override,
                },
            })
        }
        "begin" => {
            if args.len() != 1 {
                return Err(expect("\"label\""));
            }
            let label = parse_required_text(&args[0], line, "transaction label")?;
            Ok(ScriptOp::Begin { line, label })
        }
        "commit" => {
            if !args.is_empty() {
                return Err(expect("no arguments"));
            }
            Ok(ScriptOp::Commit { line })
        }
        "rollback" => {
            if !args.is_empty() {
                return Err(expect("no arguments"));
            }
            Ok(ScriptOp::Rollback { line })
        }
        "compose-scene" => Err(parse_error(
            line,
            "compose-scene is not supported in scripts",
        )),
        "instantiate-prefab" => Err(parse_error(
            line,
            "instantiate-prefab is not supported in scripts; use instantiate-library with a prefab library",
        )),
        "capture-prefab" => Err(parse_error(
            line,
            "capture-prefab is not supported in scripts",
        )),
        other => Err(parse_error(
            line,
            format!("unknown script command {other:?}"),
        )),
    }
}
