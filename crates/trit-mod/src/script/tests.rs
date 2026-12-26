//! `tests` for `script.rs`, split out in round 106: same tests,
//! same module path, the production file stays readable.

use super::*;

const TICK_0: Tick = Tick(0);

fn budgets() -> Budgets {
    Budgets::default()
}

fn run(
    source: &str,
    hook: Hook,
    tick: Tick,
) -> Result<(Vec<Command>, Script, ScriptState), RuntimeError> {
    let script = Script::compile(source, &budgets()).expect("compile");
    let mut state = script.new_state();
    let commands = script.execute(hook, &mut state, tick, &budgets())?;
    Ok((commands, script, state))
}

#[test]
fn arithmetic_and_if_else_and_signal() {
    let source = r#"
        # comment
        fn on_load {
            x = 2 + 3 * 4
            y = (x - 2) / 2
            if y == 6 {
                emit signal(text = "six")
            } else {
                emit signal(text = "other")
            }
        }
    "#;
    let (commands, script, state) = run(source, Hook::Load, TICK_0).unwrap();
    assert_eq!(commands, vec![Command::EmitSignal("six".to_owned())]);
    assert_eq!(script.variable(&state, "x"), Some(&Value::Int(14)));
    assert_eq!(script.variable(&state, "y"), Some(&Value::Int(6)));
    assert_eq!(
        script
            .code(Hook::Load)
            .unwrap()
            .iter()
            .filter(|op| matches!(op, Op::JumpIfFalse(_)))
            .count(),
        1
    );
    assert!(script.code(Hook::Tick).is_none());
}

#[test]
fn while_loop_and_persistent_variables_across_calls() {
    let source = r#"
        fn on_load {
            total = 0
            i = 0
        }
        fn on_tick {
            while i < 10 {
                total = total + i
                i = i + 1
            }
        }
    "#;
    let script = Script::compile(source, &budgets()).unwrap();
    let mut state = script.new_state();
    script
        .execute(Hook::Load, &mut state, TICK_0, &budgets())
        .unwrap();
    script
        .execute(Hook::Tick, &mut state, Tick(1), &budgets())
        .unwrap();
    assert_eq!(script.variable(&state, "total"), Some(&Value::Int(45)));
    script
        .execute(Hook::Tick, &mut state, Tick(2), &budgets())
        .unwrap();
    assert_eq!(script.variable(&state, "total"), Some(&Value::Int(45)));
    assert_eq!(script.variable(&state, "i"), Some(&Value::Int(10)));
}

#[test]
fn tick_builtin_reads_the_kernel_tick() {
    let source = r#"
        fn on_tick {
            if tick == 7 {
                emit signal(text = "seven")
            }
            seen = tick
        }
    "#;
    let (commands, script, state) = run(source, Hook::Tick, Tick(7)).unwrap();
    assert_eq!(commands, vec![Command::EmitSignal("seven".to_owned())]);
    assert_eq!(script.variable(&state, "seen"), Some(&Value::Int(7)));
    let (commands, _, _) = run(source, Hook::Tick, Tick(8)).unwrap();
    assert!(commands.is_empty());
}

#[test]
fn logic_and_comparisons_and_short_circuit() {
    let source = r#"
        fn on_load {
            a = true && false || !false
            b = 1 < 2 && 2 <= 2 && 3 > 2 && 3 >= 3 && 1 != 2
            c = false && (1 / 0 == 0)
            d = true || (1 / 0 == 0)
            if a && b && !c && d {
                emit signal(text = "ok")
            }
        }
    "#;
    let (commands, script, state) = run(source, Hook::Load, TICK_0).unwrap();
    assert_eq!(commands, vec![Command::EmitSignal("ok".to_owned())]);
    assert_eq!(script.variable(&state, "a"), Some(&Value::Bool(true)));
    assert_eq!(script.variable(&state, "c"), Some(&Value::Bool(false)));
    assert_eq!(script.variable(&state, "d"), Some(&Value::Bool(true)));
}

#[test]
fn all_command_kinds_are_emitted_in_order() {
    let source = r#"
        fn on_load {
            zone = 3
            emit spawn_box(zone = zone, center = [-1, 500, 2], half = [50, 60, 70], velocity = [1, 2, 3], mass = 9)
            emit teleport(zone = 3, body = 11, center = [10, 20, 30])
            emit set_velocity(zone = 3, body = 11, velocity = [-5, 0, 5])
            emit despawn(zone = 3, body = 11)
            emit signal(text = "done")
        }
    "#;
    let (commands, _, _) = run(source, Hook::Load, TICK_0).unwrap();
    assert_eq!(
        commands,
        vec![
            Command::SpawnBox {
                zone: 3,
                center_mm: [-1, 500, 2],
                half_mm: [50, 60, 70],
                velocity_mm_s: [1, 2, 3],
                mass: 9,
            },
            Command::Teleport {
                zone: 3,
                body: 11,
                center_mm: [10, 20, 30],
            },
            Command::SetVelocity {
                zone: 3,
                body: 11,
                velocity_mm_s: [-5, 0, 5],
            },
            Command::Despawn { zone: 3, body: 11 },
            Command::EmitSignal("done".to_owned()),
        ]
    );
}

#[test]
fn division_by_zero_traps_and_drops_staged_commands() {
    let source = r#"
        fn on_tick {
            emit signal(text = "before")
            x = 10 / 0
            emit signal(text = "after")
        }
    "#;
    let script = Script::compile(source, &budgets()).unwrap();
    let mut state = script.new_state();
    let err = script
        .execute(Hook::Tick, &mut state, Tick(1), &budgets())
        .unwrap_err();
    assert_eq!(err, RuntimeError::DivisionByZero);
    let err = Script::compile("fn on_tick { x = 5 % 0 }", &budgets())
        .unwrap()
        .execute(Hook::Tick, &mut script.new_state(), Tick(1), &budgets())
        .unwrap_err();
    assert_eq!(err, RuntimeError::DivisionByZero);
}

#[test]
fn arithmetic_overflow_traps() {
    let cases = [
        "fn on_load { x = 9223372036854775807 + 1 }",
        "fn on_load { x = -9223372036854775808 - 1 }",
        "fn on_load { x = 9223372036854775807 * 2 }",
        "fn on_load { x = -(-9223372036854775808) }",
        "fn on_load { x = -9223372036854775808 / -1 }",
        "fn on_load { x = -9223372036854775808 % -1 }",
    ];
    for source in cases {
        let script = Script::compile(source, &budgets()).unwrap();
        let err = script
            .execute(Hook::Load, &mut script.new_state(), TICK_0, &budgets())
            .unwrap_err();
        assert_eq!(err, RuntimeError::Overflow, "{source}");
    }
    // i64::MIN literal folds through unary minus and is usable as a value.
    let script = Script::compile("fn on_load { x = -9223372036854775808 }", &budgets()).unwrap();
    let mut state = script.new_state();
    script
        .execute(Hook::Load, &mut state, TICK_0, &budgets())
        .unwrap();
    assert_eq!(script.variable(&state, "x"), Some(&Value::Int(i64::MIN)));
}

#[test]
fn type_errors_and_uninitialized_reads_trap() {
    let script = Script::compile("fn on_load { x = 1 + true }", &budgets()).unwrap();
    let err = script
        .execute(Hook::Load, &mut script.new_state(), TICK_0, &budgets())
        .unwrap_err();
    assert!(matches!(err, RuntimeError::TypeMismatch { op: "add", .. }));

    let script = Script::compile("fn on_load { if 1 { x = 1 } }", &budgets()).unwrap();
    let err = script
        .execute(Hook::Load, &mut script.new_state(), TICK_0, &budgets())
        .unwrap_err();
    assert!(matches!(
        err,
        RuntimeError::TypeMismatch { op: "branch", .. }
    ));

    let script = Script::compile("fn on_load { x = 1 == \"a\" }", &budgets()).unwrap();
    let err = script
        .execute(Hook::Load, &mut script.new_state(), TICK_0, &budgets())
        .unwrap_err();
    assert!(matches!(err, RuntimeError::TypeMismatch { op: "eq", .. }));

    let script = Script::compile(
        "fn on_load { if false { maybe = 1 } y = maybe + 1 }",
        &budgets(),
    )
    .unwrap();
    let err = script
        .execute(Hook::Load, &mut script.new_state(), TICK_0, &budgets())
        .unwrap_err();
    assert_eq!(err, RuntimeError::UninitializedVariable("maybe".to_owned()));
}

#[test]
fn instruction_budget_and_stack_budget_trap() {
    let tight = Budgets {
        max_instructions_per_hook: 20,
        ..Budgets::default()
    };
    let script = Script::compile("fn on_tick { while true { x = 1 } }", &tight).unwrap();
    let err = script
        .execute(Hook::Tick, &mut script.new_state(), Tick(1), &tight)
        .unwrap_err();
    assert_eq!(err, RuntimeError::InstructionBudget { limit: 20 });

    let shallow = Budgets {
        max_stack_depth: 4,
        ..Budgets::default()
    };
    let script =
        Script::compile("fn on_load { x = 1 + (1 + (1 + (1 + (1 + 1)))) }", &shallow).unwrap();
    let err = script
        .execute(Hook::Load, &mut script.new_state(), TICK_0, &shallow)
        .unwrap_err();
    assert_eq!(err, RuntimeError::StackOverflow { limit: 4 });
}

#[test]
fn command_budget_traps_on_the_extra_emit() {
    let tight = Budgets {
        max_commands_per_hook: 3,
        ..Budgets::default()
    };
    let script = Script::compile(
        "fn on_load { i = 0 while i < 5 { emit signal(text = \"x\") i = i + 1 } }",
        &tight,
    )
    .unwrap();
    let err = script
        .execute(Hook::Load, &mut script.new_state(), TICK_0, &tight)
        .unwrap_err();
    assert_eq!(err, RuntimeError::CommandBudget { limit: 3 });
}

#[test]
fn invalid_command_arguments_trap() {
    let cases = [
        (
            "fn on_load { emit spawn_box(zone = -1, center = [0,0,0], half = [1,1,1], velocity = [0,0,0], mass = 1) }",
            "zone",
        ),
        (
            "fn on_load { emit spawn_box(zone = 1, center = [0,0,0], half = [1,-1,1], velocity = [0,0,0], mass = 1) }",
            "half",
        ),
        (
            "fn on_load { emit spawn_box(zone = 1, center = [0,0,0], half = [1,1,1], velocity = [0,0,0], mass = 5000000000) }",
            "mass",
        ),
        (
            "fn on_load { emit signal(text = 5) }",
            "string",
        ),
        (
            "fn on_load { emit despawn(zone = 1, body = -2) }",
            "body",
        ),
        (
            "fn on_load { emit teleport(zone = 1, body = 1, center = [true, 0, 0]) }",
            "int",
        ),
    ];
    for (source, needle) in cases {
        let script = Script::compile(source, &budgets()).unwrap();
        let err = script
            .execute(Hook::Load, &mut script.new_state(), TICK_0, &budgets())
            .unwrap_err();
        match err {
            RuntimeError::InvalidArgument(message) => {
                assert!(message.contains(needle), "{message} lacks {needle}");
            }
            other => panic!("expected InvalidArgument, got {other:?}"),
        }
    }
}

#[test]
fn tick_overflow_traps_only_when_tick_is_loaded() {
    let script = Script::compile("fn on_tick { x = tick }", &budgets()).unwrap();
    let err = script
        .execute(
            Hook::Tick,
            &mut script.new_state(),
            Tick(u64::MAX),
            &budgets(),
        )
        .unwrap_err();
    assert_eq!(err, RuntimeError::TickOverflow);

    let script = Script::compile("fn on_tick { x = 1 }", &budgets()).unwrap();
    let mut state = script.new_state();
    script
        .execute(Hook::Tick, &mut state, Tick(u64::MAX), &budgets())
        .unwrap();
    assert_eq!(script.variable(&state, "x"), Some(&Value::Int(1)));
}

#[test]
fn strings_booleans_and_equality() {
    let source = r#"
        fn on_load {
            a = "hi\n"
            b = a == "hi\n"
            c = true != false
            if b && c {
                emit signal(text = a)
            }
        }
    "#;
    let (commands, script, state) = run(source, Hook::Load, TICK_0).unwrap();
    assert_eq!(commands, vec![Command::EmitSignal("hi\n".to_owned())]);
    assert_eq!(
        script.variable(&state, "a"),
        Some(&Value::Str("hi\n".to_owned()))
    );
    assert_eq!(script.variable(&state, "b"), Some(&Value::Bool(true)));
}

#[test]
fn compile_errors_are_reported_with_lines() {
    let cases: &[(&str, &str)] = &[
        ("fn on_load { x = }", "expected an expression"),
        ("fn on_load { x = 1 ", "unterminated block"),
        ("fn on_load {} fn on_load {}", "duplicate hook"),
        ("fn on_nope {}", "unknown hook"),
        ("fn on_load { tick = 1 }", "cannot assign to `tick`"),
        ("fn on_load { y = x + 1 }", "never assigned"),
        (
            "fn on_load { x = 1 } fn on_tick { emit signal(text = \"unterminated) }",
            "unterminated string",
        ),
        ("fn on_load { x = 1 + 2 } garbage", "expected `fn"),
        (
            "fn on_load { if true { x = 1 } else if false { x = 2 } }",
            "expected `{`",
        ),
        ("fn on_load { X = 1 }", "lowercase"),
        ("fn on_load { x = 9223372036854775808 }", "out of range"),
        ("fn on_load { emit nope(x = 1) }", "unknown emit command"),
        ("fn on_load { emit signal() }", "missing field `text`"),
        (
            "fn on_load { emit signal(text = \"a\", text = \"b\") }",
            "duplicate field",
        ),
        (
            "fn on_load { emit signal(text = \"a\", extra = 1) }",
            "unknown field",
        ),
        (
            "fn on_load { emit despawn(zone = [1,2,3], body = 1) }",
            "scalar",
        ),
        (
            "fn on_load { emit teleport(zone = 1, body = 1, center = 5) }",
            "vector",
        ),
        ("fn on_load { x = 1 < 2 < 3 }", "expected a statement"),
        ("fn on_load { x = 1 & 2 }", "expected `&&`"),
    ];
    for (source, needle) in cases {
        let err = Script::compile(source, &budgets()).unwrap_err();
        assert!(
            err.message.contains(needle),
            "source {source:?}: error {err} lacks {needle:?}"
        );
        assert!(err.line >= 1, "{err}");
    }
}

#[test]
fn compile_budgets_are_enforced() {
    let small = Budgets {
        max_source_bytes: 40,
        max_variables: 2,
        max_variable_name_len: 6,
        max_value_len: 5,
        ..Budgets::default()
    };
    let err = Script::compile("fn on_load { a = 1 b = 2 c = 3 }", &small).unwrap_err();
    assert!(err.message.contains("too many variables"), "{err}");

    let err = Script::compile("fn on_load { abcdefg = 1 }", &small).unwrap_err();
    assert!(err.message.contains("variable name"), "{err}");

    let err = Script::compile("fn on_load { a = \"123456\" }", &small).unwrap_err();
    assert!(err.message.contains("string literal"), "{err}");

    let normal = Budgets::default();
    let long = format!("fn on_load {{ a = \"{}\" }}", "x".repeat(300));
    let err = Script::compile(&long, &normal).unwrap_err();
    assert!(err.message.contains("string literal is 300 bytes"), "{err}");

    let oversized = format!("fn on_load {{ a = 1 }}{}", " ".repeat(40));
    let err = Script::compile(&oversized, &small).unwrap_err();
    assert_eq!(err.line, 0);
    assert!(err.message.contains("source is"), "{err}");

    let err = Script::compile(
        &format!("fn on_load {{ a = 1 }}\n{}", "#".repeat(70_000)),
        &normal,
    )
    .unwrap_err();
    assert!(err.message.contains("source is"), "{err}");
}
