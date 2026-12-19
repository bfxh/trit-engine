//! End-to-end tests for the `trit-wasm` sandbox: real WAT compiled with `wat`, executed by
//! the `wasmi` interpreter, with commands replayed through `trit-replay` into `trit-world`.

use trit_mod::Command;
use trit_replay::{apply_command, ReplayCommand, ReplayEffect};
use trit_wasm::{
    WasmConfig, WasmError, WasmModule, WasmSandbox, WasmSandboxConfig, DEFAULT_FUEL_PER_HOOK,
    DEFAULT_MAX_COMMANDS_PER_HOOK, DEFAULT_MAX_MEMORY_PAGES, DEFAULT_MAX_MODULE_BYTES,
    DEFAULT_MAX_MODULE_NAME_BYTES, DEFAULT_MAX_SIGNAL_BYTES, DEFAULT_MAX_TABLE_ELEMENTS,
    HARD_MAX_COMMANDS_PER_HOOK, HARD_MAX_FUEL_PER_HOOK, HARD_MAX_MEMORY_PAGES,
    HARD_MAX_MODULE_BYTES, HARD_MAX_MODULE_NAME_BYTES, HARD_MAX_SIGNAL_BYTES,
    HARD_MAX_TABLE_ELEMENTS, WASM_PAGE_BYTES,
};
use trit_world::World;

fn wat(source: &str) -> Vec<u8> {
    wat::parse_str(source).expect("test WAT must compile")
}

fn sandbox() -> WasmSandbox {
    WasmSandbox::new(WasmConfig::default()).expect("default config must be valid")
}

fn sandbox_with(config: WasmConfig) -> WasmSandbox {
    WasmSandbox::new(config).expect("test config must be valid")
}

fn load_source(sandbox: &WasmSandbox, name: &str, source: &str) -> WasmModule {
    sandbox.load(name, &wat(source)).expect("module must load")
}

/// Asserts that `on_tick` on a fresh instance fails with an error matching `check`, disables
/// the instance, and makes every later hook call return `Disabled`.
fn assert_tick_fails(
    sandbox: &WasmSandbox,
    module: &WasmModule,
    tick: i64,
    check: impl FnOnce(&WasmError) -> bool,
) -> WasmError {
    let mut instance = sandbox.instantiate(module).expect("instantiate");
    let error = instance.on_tick(tick).expect_err("hook must fail");
    assert!(check(&error), "unexpected error: {error:?}");
    assert!(instance.is_disabled());
    assert_eq!(
        instance.on_tick(tick.wrapping_add(1)),
        Err(WasmError::Disabled)
    );
    assert!(matches!(instance.on_load(), Err(WasmError::Disabled)));
    error
}

/// Asserts that `on_load` on a fresh instance fails with `InvalidArgument`, disables the
/// instance, and makes further calls return `Disabled`.
fn assert_on_load_invalid(sandbox: &WasmSandbox, source: &str) -> WasmError {
    let module = load_source(sandbox, "invalid", source);
    let mut instance = sandbox.instantiate(&module).expect("instantiate");
    let error = instance.on_load().expect_err("hook must fail");
    assert!(
        matches!(error, WasmError::InvalidArgument(_)),
        "expected InvalidArgument, got {error:?}"
    );
    assert!(instance.is_disabled());
    assert_eq!(instance.on_tick(0), Err(WasmError::Disabled));
    assert_eq!(instance.on_load(), Err(WasmError::Disabled));
    error
}

// -------------------------------------------------------------------------------------------
// Full ABI, hook wiring and replay into the world
// -------------------------------------------------------------------------------------------

#[test]
fn full_abi_commands_replay_into_world() {
    let sandbox = sandbox();
    let source = r#"
        (module
          (import "trit" "spawn_box" (func $spawn (param i64 i64 i64 i64 i64 i64 i64 i64 i64 i64 i32)))
          (import "trit" "despawn" (func $despawn (param i64 i64)))
          (import "trit" "teleport" (func $teleport (param i64 i64 i64 i64 i64)))
          (import "trit" "set_velocity" (func $set_velocity (param i64 i64 i64 i64 i64)))
          (import "trit" "emit_signal" (func $emit (param i32 i32)))
          (memory (export "memory") 1)
          (data (i32.const 16) "door ready")
          (func (export "on_load")
            (call $spawn
              (i64.const 1) (i64.const 100) (i64.const -200) (i64.const 300)
              (i64.const 10) (i64.const 20) (i64.const 30)
              (i64.const 5) (i64.const -6) (i64.const 7)
              (i32.const 42))
            (call $emit (i32.const 16) (i32.const 10)))
          (func (export "on_tick") (param $tick i64)
            (if (i64.eq (local.get $tick) (i64.const 7))
              (then
                (call $teleport (i64.const 1) (i64.const 1) (i64.const 500) (i64.const 600) (i64.const 700))
                (call $set_velocity (i64.const 1) (i64.const 1) (i64.const 1) (i64.const 2) (i64.const -3))
                (call $emit (i32.const 18) (i32.const 2))))
            (if (i64.eq (local.get $tick) (i64.const 9))
              (then (call $despawn (i64.const 1) (i64.const 1))))))
    "#;
    let module = load_source(&sandbox, "door", source);
    assert!(module.has_on_load());
    assert!(module.has_on_tick());
    assert!(module.has_memory());
    assert_eq!(module.name(), "door");
    let mut instance = sandbox.instantiate(&module).expect("instantiate");
    assert!(!instance.is_disabled());

    let expected_load = vec![
        Command::SpawnBox {
            zone: 1,
            center_mm: [100, -200, 300],
            half_mm: [10, 20, 30],
            velocity_mm_s: [5, -6, 7],
            mass: 42,
        },
        Command::EmitSignal("door ready".to_owned()),
    ];
    let load_commands = instance.on_load().expect("on_load");
    assert_eq!(load_commands, expected_load);

    // Replay the load commands into a real world through trit-replay.
    let mut world = World::default();
    world.zone_mut(1);
    let load_effects: Vec<ReplayEffect> = load_commands
        .into_iter()
        .map(|command| {
            let replay = ReplayCommand::from(command);
            apply_command(&mut world, &replay).expect("apply load command")
        })
        .collect();
    assert_eq!(
        load_effects,
        vec![
            // World::default assigns body ids starting at 1.
            ReplayEffect::Body(1),
            ReplayEffect::Signal("door ready".to_owned()),
        ]
    );
    // Signals do not change the world.
    assert!(world.zone(1).and_then(|zone| zone.body(1)).is_some());
    {
        let body = world
            .zone(1)
            .and_then(|zone| zone.body(1))
            .expect("spawned body");
        assert_eq!(body.center_mm, [100, -200, 300]);
        assert_eq!(body.half_mm, [10, 20, 30]);
        assert_eq!(body.velocity_mm_s, [5, -6, 7]);
    }
    assert_eq!(world.ticks(), 0);

    // Tick 6 emits nothing and leaves the world untouched.
    assert_eq!(instance.on_tick(6), Ok(Vec::new()));
    assert_eq!(world.body_count(), 1);

    // Tick 7: teleport, set_velocity, signal.
    let tick7 = instance.on_tick(7).expect("on_tick(7)");
    assert_eq!(
        tick7,
        vec![
            Command::Teleport {
                zone: 1,
                body: 1,
                center_mm: [500, 600, 700],
            },
            Command::SetVelocity {
                zone: 1,
                body: 1,
                velocity_mm_s: [1, 2, -3],
            },
            Command::EmitSignal("or".to_owned()),
        ]
    );
    let mut tick7_iter = tick7.into_iter();
    let teleport_cmd = ReplayCommand::from(tick7_iter.next().expect("teleport"));
    let velocity_cmd = ReplayCommand::from(tick7_iter.next().expect("set_velocity"));
    let signal_cmd = ReplayCommand::from(tick7_iter.next().expect("signal"));
    assert!(tick7_iter.next().is_none());
    assert_eq!(
        apply_command(&mut world, &teleport_cmd).expect("apply teleport"),
        ReplayEffect::Changed
    );
    assert_eq!(
        apply_command(&mut world, &velocity_cmd).expect("apply set_velocity"),
        ReplayEffect::Changed
    );
    let center_before_signal;
    let velocity_before_signal;
    {
        let body = world
            .zone(1)
            .and_then(|zone| zone.body(1))
            .expect("body after teleport");
        center_before_signal = body.center_mm;
        velocity_before_signal = body.velocity_mm_s;
    }
    assert_eq!(center_before_signal, [500, 600, 700]);
    assert_eq!(velocity_before_signal, [1, 2, -3]);
    assert_eq!(
        apply_command(&mut world, &signal_cmd).expect("apply signal"),
        ReplayEffect::Signal("or".to_owned())
    );
    // Applying the signal must not modify the world.
    {
        let body = world
            .zone(1)
            .and_then(|zone| zone.body(1))
            .expect("body after signal");
        assert_eq!(body.center_mm, center_before_signal);
        assert_eq!(body.velocity_mm_s, velocity_before_signal);
    }
    assert_eq!(world.ticks(), 0);

    // Tick 9: despawn.
    let tick9 = instance.on_tick(9).expect("on_tick(9)");
    assert_eq!(tick9, vec![Command::Despawn { zone: 1, body: 1 }]);
    let despawn_cmd = ReplayCommand::from(tick9.into_iter().next().expect("despawn"));
    assert_eq!(
        apply_command(&mut world, &despawn_cmd).expect("apply despawn"),
        ReplayEffect::Changed
    );
    assert!(world.zone(1).and_then(|zone| zone.body(1)).is_none());
    assert_eq!(world.bodies().count(), 0);
    assert!(!instance.is_disabled());
}

// -------------------------------------------------------------------------------------------
// Hook lifecycle
// -------------------------------------------------------------------------------------------

#[test]
fn on_load_runs_once_and_missing_hooks_are_noops() {
    let sandbox = sandbox();
    let sig = |text: &str| Ok(vec![Command::EmitSignal(text.to_owned())]);

    // Both hooks present.
    let both = load_source(
        &sandbox,
        "both",
        r#"
        (module
          (import "trit" "emit_signal" (func $emit (param i32 i32)))
          (memory (export "memory") 1)
          (data (i32.const 0) "load")
          (data (i32.const 8) "tick")
          (func (export "on_load") (call $emit (i32.const 0) (i32.const 4)))
          (func (export "on_tick") (param $tick i64)
            (if (i64.eq (local.get $tick) (i64.const 1))
              (then (call $emit (i32.const 8) (i32.const 4))))))
        "#,
    );
    let mut instance = sandbox.instantiate(&both).expect("instantiate");
    assert_eq!(instance.name(), "both");
    assert_eq!(instance.module_name(), "both");
    assert_eq!(instance.on_load(), sig("load"));
    assert_eq!(instance.on_load(), Err(WasmError::AlreadyLoaded));
    assert!(!instance.is_disabled());
    assert_eq!(instance.on_tick(0), Ok(Vec::new()));
    assert_eq!(instance.on_tick(1), sig("tick"));
    assert_eq!(instance.on_tick(1), sig("tick"));
    assert_eq!(instance.on_load(), Err(WasmError::AlreadyLoaded));
    assert!(!instance.is_disabled());

    // Neither hook.
    let bare = load_source(&sandbox, "bare", r#"(module (memory (export "memory") 1))"#);
    assert!(!bare.has_on_load());
    assert!(!bare.has_on_tick());
    assert!(bare.has_memory());
    let mut instance = sandbox.instantiate(&bare).expect("instantiate");
    assert_eq!(instance.on_tick(5), Ok(Vec::new()));
    assert_eq!(instance.on_tick(-5), Ok(Vec::new()));
    assert_eq!(instance.on_load(), Ok(Vec::new()));
    assert_eq!(instance.on_load(), Err(WasmError::AlreadyLoaded));
    assert_eq!(instance.on_tick(1), Ok(Vec::new()));
    assert!(!instance.is_disabled());

    // Only on_tick: on_load is a no-op that still consumes the single load.
    let only_tick = load_source(
        &sandbox,
        "only_tick",
        r#"
        (module
          (import "trit" "emit_signal" (func $emit (param i32 i32)))
          (memory (export "memory") 1)
          (data (i32.const 0) "t")
          (func (export "on_tick") (param i64) (call $emit (i32.const 0) (i32.const 1))))
        "#,
    );
    assert!(!only_tick.has_on_load());
    assert!(only_tick.has_on_tick());
    let mut instance = sandbox.instantiate(&only_tick).expect("instantiate");
    assert_eq!(instance.on_tick(42), sig("t"));
    assert_eq!(instance.on_load(), Ok(Vec::new()));
    assert_eq!(instance.on_load(), Err(WasmError::AlreadyLoaded));
    assert_eq!(instance.on_tick(42), sig("t"));

    // Only on_load: on_tick is a no-op that does not consume fuel or disable.
    let only_load = load_source(
        &sandbox,
        "only_load",
        r#"
        (module
          (import "trit" "emit_signal" (func $emit (param i32 i32)))
          (memory (export "memory") 1)
          (data (i32.const 0) "l")
          (func (export "on_load") (call $emit (i32.const 0) (i32.const 1))))
        "#,
    );
    assert!(only_load.has_on_load());
    assert!(!only_load.has_on_tick());
    let mut instance = sandbox.instantiate(&only_load).expect("instantiate");
    assert_eq!(instance.on_load(), sig("l"));
    let fuel = instance.fuel_remaining().expect("fuel");
    assert_eq!(instance.on_tick(0), Ok(Vec::new()));
    assert_eq!(instance.fuel_remaining().expect("fuel"), fuel);
    assert!(!instance.is_disabled());
}

// -------------------------------------------------------------------------------------------
// Isolation, reuse and fresh command buffers
// -------------------------------------------------------------------------------------------

#[test]
fn instances_are_isolated_and_module_is_reusable() {
    let sandbox = sandbox();
    let module = load_source(
        &sandbox,
        "counter",
        r#"
        (module
          (import "trit" "emit_signal" (func $emit (param i32 i32)))
          (memory (export "memory") 1)
          (data (i32.const 0) "XXXX")
          (global $n (mut i32) (i32.const 0))
          (func (export "on_tick") (param $tick i64)
            (local $idx i32)
            (local.set $idx (global.get $n))
            (i32.store8 (local.get $idx) (i32.add (i32.const 97) (local.get $idx)))
            (global.set $n (i32.add (local.get $idx) (i32.const 1)))
            (call $emit (i32.const 0) (i32.const 4))))
        "#,
    );
    let mut a = sandbox.instantiate(&module).expect("instantiate a");
    let mut b = sandbox.instantiate(&module).expect("instantiate b");
    let mut c = sandbox.instantiate(&module).expect("instantiate c");
    let sig = |text: &str| Ok(vec![Command::EmitSignal(text.to_owned())]);

    // A writes its own memory and increments its own global.
    assert_eq!(a.on_tick(1), sig("aXXX"));
    // B and C, instantiated from the same module, start from pristine memory and globals.
    assert_eq!(b.on_tick(1), sig("aXXX"));
    assert_eq!(a.on_tick(2), sig("abXX"));
    assert_eq!(c.on_tick(1), sig("aXXX"));
    assert_eq!(b.on_tick(2), sig("abXX"));
    assert_eq!(a.on_tick(3), sig("abcX"));
    assert_eq!(b.on_tick(3), sig("abcX"));
    assert_eq!(c.on_tick(2), sig("abXX"));
    assert!(!a.is_disabled());
    assert!(!b.is_disabled());
    assert!(!c.is_disabled());

    // A fresh module instance: commands from one hook call are never retained by the next.
    let module = load_source(
        &sandbox,
        "fresh",
        r#"
        (module
          (import "trit" "emit_signal" (func $emit (param i32 i32)))
          (memory (export "memory") 1)
          (data (i32.const 0) "one")
          (func (export "on_tick") (param $tick i64)
            (if (i64.eq (local.get $tick) (i64.const 1))
              (then (call $emit (i32.const 0) (i32.const 3))))))
        "#,
    );
    let mut instance = sandbox.instantiate(&module).expect("instantiate");
    assert_eq!(instance.on_tick(1), sig("one"));
    assert_eq!(instance.on_tick(2), Ok(Vec::new()));
    assert_eq!(instance.on_tick(1), sig("one"));
}

// -------------------------------------------------------------------------------------------
// Fuel
// -------------------------------------------------------------------------------------------

#[test]
fn infinite_loops_are_stopped_by_fuel_and_disable_without_commands() {
    let config = WasmConfig {
        fuel_per_hook: 5_000,
        ..WasmConfig::default()
    };
    let sandbox = sandbox_with(config);

    // on_load: emits a command, then spins forever.
    let module = load_source(
        &sandbox,
        "spin_load",
        r#"
        (module
          (import "trit" "emit_signal" (func $emit (param i32 i32)))
          (memory (export "memory") 1)
          (data (i32.const 0) "never")
          (func (export "on_load")
            (call $emit (i32.const 0) (i32.const 5))
            (loop $forever (br $forever))))
        "#,
    );
    let mut instance = sandbox.instantiate(&module).expect("instantiate");
    assert_eq!(
        instance.on_load(),
        Err(WasmError::OutOfFuel { limit: 5_000 })
    );
    assert!(instance.is_disabled());
    assert!(instance.fuel_remaining().expect("fuel") <= 5_000);
    // Disabled wins over AlreadyLoaded and over the no-op tick.
    assert_eq!(instance.on_load(), Err(WasmError::Disabled));
    assert_eq!(instance.on_tick(1), Err(WasmError::Disabled));

    // on_tick: on_load succeeds, then a tick emits and spins forever.
    let module = load_source(
        &sandbox,
        "spin_tick",
        r#"
        (module
          (import "trit" "emit_signal" (func $emit (param i32 i32)))
          (memory (export "memory") 1)
          (data (i32.const 0) "ok")
          (data (i32.const 8) "never")
          (func (export "on_load") (call $emit (i32.const 0) (i32.const 2)))
          (func (export "on_tick") (param i64)
            (call $emit (i32.const 8) (i32.const 5))
            (loop $forever (br $forever))))
        "#,
    );
    let mut instance = sandbox.instantiate(&module).expect("instantiate");
    assert_eq!(
        instance.on_load(),
        Ok(vec![Command::EmitSignal("ok".to_owned())])
    );
    assert_eq!(
        instance.on_tick(1),
        Err(WasmError::OutOfFuel { limit: 5_000 })
    );
    assert!(instance.is_disabled());
    assert_eq!(instance.on_tick(2), Err(WasmError::Disabled));
    assert_eq!(instance.on_load(), Err(WasmError::Disabled));
}

#[test]
fn fuel_is_reset_per_hook_and_exact_boundary_is_deterministic() {
    let source = r#"
        (module
          (import "trit" "emit_signal" (func $emit (param i32 i32)))
          (memory (export "memory") 1)
          (data (i32.const 0) "tick")
          (func (export "on_tick") (param $tick i64)
            (nop) (nop) (nop) (nop) (nop) (nop) (nop) (nop)
            (nop) (nop) (nop) (nop) (nop) (nop) (nop) (nop)
            (call $emit (i32.const 0) (i32.const 4))))
    "#;

    let big = sandbox_with(WasmConfig {
        fuel_per_hook: 10_000,
        ..WasmConfig::default()
    });
    let module = load_source(&big, "fuel", source);
    let mut instance = big.instantiate(&module).expect("instantiate");
    let expected = vec![Command::EmitSignal("tick".to_owned())];
    assert_eq!(instance.on_tick(1), Ok(expected.clone()));
    let remaining_first = instance.fuel_remaining().expect("fuel");
    let consumed = 10_000 - remaining_first;
    assert!(consumed > 0, "hook must consume fuel");
    // Same hook, different tick: identical fuel use because every hook resets fuel.
    assert_eq!(instance.on_tick(2), Ok(expected.clone()));
    assert_eq!(instance.fuel_remaining().expect("fuel"), remaining_first);

    // Exactly enough fuel succeeds, and is reset for every call.
    let exact = sandbox_with(WasmConfig {
        fuel_per_hook: consumed,
        ..WasmConfig::default()
    });
    let module = load_source(&exact, "fuel", source);
    let mut instance = exact.instantiate(&module).expect("instantiate");
    for tick in 0..3 {
        assert_eq!(instance.on_tick(tick), Ok(expected.clone()));
        assert_eq!(instance.fuel_remaining().expect("fuel"), 0);
    }
    assert!(!instance.is_disabled());

    // One fuel short fails with OutOfFuel, drops the staged command and disables.
    let short = sandbox_with(WasmConfig {
        fuel_per_hook: consumed - 1,
        ..WasmConfig::default()
    });
    let module = load_source(&short, "fuel", source);
    let mut instance = short.instantiate(&module).expect("instantiate");
    assert_eq!(
        instance.on_tick(1),
        Err(WasmError::OutOfFuel {
            limit: consumed - 1
        })
    );
    assert!(instance.is_disabled());
    assert_eq!(instance.on_tick(2), Err(WasmError::Disabled));
}

// -------------------------------------------------------------------------------------------
// Command limit
// -------------------------------------------------------------------------------------------

fn emit_loop_module(count: u32) -> String {
    format!(
        r#"
        (module
          (import "trit" "emit_signal" (func $emit (param i32 i32)))
          (memory (export "memory") 1)
          (data (i32.const 0) "x")
          (func (export "on_load") (local $i i32)
            (local.set $i (i32.const 0))
            (loop $l
              (call $emit (i32.const 0) (i32.const 1))
              (local.set $i (i32.add (local.get $i) (i32.const 1)))
              (br_if $l (i32.lt_u (local.get $i) (i32.const {count}))))))
        "#
    )
}

#[test]
fn command_limit_traps_and_discards_the_whole_hook() {
    let sandbox = sandbox_with(WasmConfig {
        max_commands_per_hook: 3,
        ..WasmConfig::default()
    });

    // 10 emits with a limit of 3: the 4th call traps and everything is discarded.
    let module = load_source(&sandbox, "too_many", &emit_loop_module(10));
    let mut instance = sandbox.instantiate(&module).expect("instantiate");
    assert_eq!(
        instance.on_load(),
        Err(WasmError::CommandLimit { limit: 3 })
    );
    assert!(instance.is_disabled());
    assert_eq!(instance.on_load(), Err(WasmError::Disabled));
    assert_eq!(instance.on_tick(0), Err(WasmError::Disabled));

    // Exactly 3 emits succeed and are returned in order.
    let module = load_source(&sandbox, "exact", &emit_loop_module(3));
    let mut instance = sandbox.instantiate(&module).expect("instantiate");
    assert_eq!(
        instance.on_load(),
        Ok(vec![Command::EmitSignal("x".to_owned()); 3])
    );
    assert!(!instance.is_disabled());

    // One over the limit fails.
    let module = load_source(&sandbox, "one_over", &emit_loop_module(4));
    let mut instance = sandbox.instantiate(&module).expect("instantiate");
    assert_eq!(
        instance.on_load(),
        Err(WasmError::CommandLimit { limit: 3 })
    );
    assert!(instance.is_disabled());
}

// -------------------------------------------------------------------------------------------
// emit_signal boundary checks
// -------------------------------------------------------------------------------------------

fn signal_module(ptr: i32, len: i32) -> String {
    format!(
        r#"
        (module
          (import "trit" "emit_signal" (func $emit (param i32 i32)))
          (memory (export "memory") 1)
          (data (i32.const 0) "\ff")
          (data (i32.const 4) "ok")
          (func (export "on_tick") (param $tick i64)
            (call $emit (i32.const {ptr}) (i32.const {len}))))
        "#
    )
}

#[test]
fn emit_signal_rejects_bad_ranges_and_encodings() {
    let sandbox = sandbox();
    let memory_size = 65_536usize;

    let bounds_cases: [(i32, i32); 6] = [
        (-1, 1),
        (4, -1),
        (65_530, 10),
        (65_536, 1),
        (i32::MAX, 10),
        (i32::MAX, 2),
    ];
    for (ptr, len) in bounds_cases {
        let module = load_source(&sandbox, "bounds", &signal_module(ptr, len));
        assert_tick_fails(&sandbox, &module, 1, |error| {
            matches!(
                error,
                WasmError::SignalOutOfBounds {
                    ptr: p,
                    len: l,
                    memory_size: m,
                } if *p == ptr && *l == len && *m == memory_size
            )
        });
    }

    // Non-UTF-8 byte at offset 0.
    let module = load_source(&sandbox, "utf8", &signal_module(0, 1));
    assert_tick_fails(&sandbox, &module, 1, |error| {
        matches!(error, WasmError::InvalidUtf8)
    });

    // Default max_signal_bytes is 1024: 1025 bytes is too large even though in bounds.
    let module = load_source(&sandbox, "long", &signal_module(4, 1025));
    assert_tick_fails(&sandbox, &module, 1, |error| {
        matches!(
            error,
            WasmError::SignalTooLarge {
                len: 1025,
                max: 1024
            }
        )
    });

    // Custom limit 8: 9 bytes rejected, 8 bytes accepted at the exact boundary.
    let small = sandbox_with(WasmConfig {
        max_signal_bytes: 8,
        ..WasmConfig::default()
    });
    let module = load_source(&small, "too_long", &signal_module(4, 9));
    assert_tick_fails(&small, &module, 1, |error| {
        matches!(error, WasmError::SignalTooLarge { len: 9, max: 8 })
    });
    let module = load_source(&small, "fits", &signal_module(4, 8));
    let mut instance = small.instantiate(&module).expect("instantiate");
    assert_eq!(
        instance.on_tick(1),
        Ok(vec![Command::EmitSignal("ok\0\0\0\0\0\0".to_owned())])
    );

    // Valid reads at boundaries.
    let module = load_source(&sandbox, "valid_mid", &signal_module(4, 2));
    let mut instance = sandbox.instantiate(&module).expect("instantiate");
    assert_eq!(
        instance.on_tick(1),
        Ok(vec![Command::EmitSignal("ok".to_owned())])
    );

    // Range ending exactly at the end of memory succeeds.
    let module = load_source(&sandbox, "valid_tail", &signal_module(65_530, 6));
    let mut instance = sandbox.instantiate(&module).expect("instantiate");
    assert_eq!(
        instance.on_tick(1),
        Ok(vec![Command::EmitSignal("\0".repeat(6))])
    );

    // Zero-length reads succeed at ptr == memory size and at ptr 0 (ignoring the 0xFF byte).
    let module = load_source(&sandbox, "empty_end", &signal_module(65_536, 0));
    let mut instance = sandbox.instantiate(&module).expect("instantiate");
    assert_eq!(
        instance.on_tick(1),
        Ok(vec![Command::EmitSignal(String::new())])
    );
    let module = load_source(&sandbox, "empty_start", &signal_module(0, 0));
    let mut instance = sandbox.instantiate(&module).expect("instantiate");
    assert_eq!(
        instance.on_tick(1),
        Ok(vec![Command::EmitSignal(String::new())])
    );

    // Zero length one byte past the end is out of bounds.
    let module = load_source(&sandbox, "empty_past", &signal_module(65_537, 0));
    assert_tick_fails(&sandbox, &module, 1, |error| {
        matches!(error, WasmError::SignalOutOfBounds { .. })
    });
}

#[test]
fn emit_signal_reads_multibyte_utf8() {
    let sandbox = sandbox();
    let module = load_source(
        &sandbox,
        "utf8",
        r#"
        (module
          (import "trit" "emit_signal" (func $emit (param i32 i32)))
          (memory (export "memory") 1)
          (data (i32.const 8) "héllo")
          (func (export "on_tick") (param i64) (call $emit (i32.const 8) (i32.const 6))))
        "#,
    );
    let mut instance = sandbox.instantiate(&module).expect("instantiate");
    assert_eq!(
        instance.on_tick(0),
        Ok(vec![Command::EmitSignal("héllo".to_owned())])
    );
}

// -------------------------------------------------------------------------------------------
// Host argument validation
// -------------------------------------------------------------------------------------------

fn spawn_module(
    zone: i64,
    center: [i64; 3],
    half: [i64; 3],
    velocity: [i64; 3],
    mass: i32,
) -> String {
    format!(
        r#"
        (module
          (import "trit" "spawn_box" (func $spawn (param i64 i64 i64 i64 i64 i64 i64 i64 i64 i64 i32)))
          (func (export "on_load")
            (call $spawn
              (i64.const {zone})
              (i64.const {cx}) (i64.const {cy}) (i64.const {cz})
              (i64.const {hx}) (i64.const {hy}) (i64.const {hz})
              (i64.const {vx}) (i64.const {vy}) (i64.const {vz})
              (i32.const {mass}))))
        "#,
        cx = center[0],
        cy = center[1],
        cz = center[2],
        hx = half[0],
        hy = half[1],
        hz = half[2],
        vx = velocity[0],
        vy = velocity[1],
        vz = velocity[2],
    )
}

fn despawn_module(zone: i64, body: i64) -> String {
    format!(
        r#"
        (module
          (import "trit" "despawn" (func $despawn (param i64 i64)))
          (func (export "on_load")
            (call $despawn (i64.const {zone}) (i64.const {body}))))
        "#
    )
}

fn teleport_module(zone: i64, body: i64, center: [i64; 3]) -> String {
    format!(
        r#"
        (module
          (import "trit" "teleport" (func $teleport (param i64 i64 i64 i64 i64)))
          (func (export "on_load")
            (call $teleport (i64.const {zone}) (i64.const {body})
              (i64.const {cx}) (i64.const {cy}) (i64.const {cz}))))
        "#,
        cx = center[0],
        cy = center[1],
        cz = center[2],
    )
}

fn set_velocity_module(zone: i64, body: i64, velocity: [i64; 3]) -> String {
    format!(
        r#"
        (module
          (import "trit" "set_velocity" (func $set_velocity (param i64 i64 i64 i64 i64)))
          (func (export "on_load")
            (call $set_velocity (i64.const {zone}) (i64.const {body})
              (i64.const {vx}) (i64.const {vy}) (i64.const {vz}))))
        "#,
        vx = velocity[0],
        vy = velocity[1],
        vz = velocity[2],
    )
}

#[test]
fn spawn_box_argument_validation() {
    let sandbox = sandbox();
    let unit = [1i64, 1, 1];
    let zero = [0i64, 0, 0];

    // Invalid cases: each traps with InvalidArgument and disables the instance.
    let bad_sources = [
        spawn_module(0, zero, unit, zero, 1),
        spawn_module(-7, zero, unit, zero, 1),
        spawn_module(i64::MIN, zero, unit, zero, 1),
        spawn_module(1, zero, [0, 1, 1], zero, 1),
        spawn_module(1, zero, [1, -1, 1], zero, 1),
        spawn_module(1, zero, [1, 1, i64::MIN], zero, 1),
        spawn_module(1, [i64::MAX, 0, 0], unit, zero, 1),
        spawn_module(1, [i64::MIN, 0, 0], unit, zero, 1),
        spawn_module(1, [0, i64::MAX, 0], unit, zero, 1),
        spawn_module(1, [0, i64::MIN, 0], unit, zero, 1),
        spawn_module(1, [0, 0, i64::MAX], unit, zero, 1),
        spawn_module(1, [0, 0, i64::MIN], unit, zero, 1),
        spawn_module(1, [i64::MAX - 1, 0, 0], [2, 1, 1], zero, 1),
        spawn_module(1, zero, unit, zero, -1),
        spawn_module(1, zero, unit, zero, i32::MIN),
    ];
    for source in &bad_sources {
        assert_on_load_invalid(&sandbox, source);
    }

    // Valid: checked bounds right at the i64 edges, mass 0 and mass i32::MAX.
    let valid = spawn_module(
        1,
        [i64::MAX - 1, i64::MIN + 1, 0],
        unit,
        [i64::MIN, i64::MAX, -5],
        0,
    );
    let module = load_source(&sandbox, "valid", &valid);
    let mut instance = sandbox.instantiate(&module).expect("instantiate");
    assert_eq!(
        instance.on_load(),
        Ok(vec![Command::SpawnBox {
            zone: 1,
            center_mm: [i64::MAX - 1, i64::MIN + 1, 0],
            half_mm: unit,
            velocity_mm_s: [i64::MIN, i64::MAX, -5],
            mass: 0,
        }])
    );
    assert!(!instance.is_disabled());

    let valid = spawn_module(9, zero, [5, 6, 7], zero, i32::MAX);
    let module = load_source(&sandbox, "valid_mass", &valid);
    let mut instance = sandbox.instantiate(&module).expect("instantiate");
    assert_eq!(
        instance.on_load(),
        Ok(vec![Command::SpawnBox {
            zone: 9,
            center_mm: zero,
            half_mm: [5, 6, 7],
            velocity_mm_s: zero,
            mass: i32::MAX as u32,
        }])
    );
}

#[test]
fn despawn_teleport_set_velocity_argument_validation() {
    let sandbox = sandbox();
    let unit = [1i64, 2, 3];

    // despawn
    for source in [
        despawn_module(0, 0),
        despawn_module(1, -1),
        despawn_module(-3, 5),
        despawn_module(i64::MIN, i64::MIN),
    ] {
        assert_on_load_invalid(&sandbox, &source);
    }
    for (zone, body) in [(1, 0), (i64::MAX, i64::MAX), (5, 123)] {
        let module = load_source(&sandbox, "despawn", &despawn_module(zone, body));
        let mut instance = sandbox.instantiate(&module).expect("instantiate");
        assert_eq!(
            instance.on_load(),
            Ok(vec![Command::Despawn {
                zone: zone as u64,
                body: body as u64
            }])
        );
    }

    // teleport
    for source in [
        teleport_module(0, 0, unit),
        teleport_module(1, -1, unit),
        teleport_module(-1, 0, unit),
        teleport_module(2, i64::MIN, unit),
    ] {
        assert_on_load_invalid(&sandbox, &source);
    }
    let extreme = [i64::MIN, i64::MAX, -1];
    let module = load_source(&sandbox, "teleport", &teleport_module(2, 7, extreme));
    let mut instance = sandbox.instantiate(&module).expect("instantiate");
    assert_eq!(
        instance.on_load(),
        Ok(vec![Command::Teleport {
            zone: 2,
            body: 7,
            center_mm: extreme,
        }])
    );

    // set_velocity
    for source in [
        set_velocity_module(0, 0, unit),
        set_velocity_module(1, -1, unit),
        set_velocity_module(0, -1, unit),
        set_velocity_module(i64::MIN, 0, unit),
    ] {
        assert_on_load_invalid(&sandbox, &source);
    }
    let extreme = [i64::MIN, i64::MAX, 0];
    let module = load_source(
        &sandbox,
        "set_velocity",
        &set_velocity_module(1, 0, extreme),
    );
    let mut instance = sandbox.instantiate(&module).expect("instantiate");
    assert_eq!(
        instance.on_load(),
        Ok(vec![Command::SetVelocity {
            zone: 1,
            body: 0,
            velocity_mm_s: extreme,
        }])
    );
}

#[test]
fn a_failed_host_call_drops_commands_staged_earlier_in_the_same_hook() {
    let sandbox = sandbox();
    let module = load_source(
        &sandbox,
        "partial",
        r#"
        (module
          (import "trit" "despawn" (func $despawn (param i64 i64)))
          (import "trit" "spawn_box" (func $spawn (param i64 i64 i64 i64 i64 i64 i64 i64 i64 i64 i32)))
          (func (export "on_load")
            (call $despawn (i64.const 1) (i64.const 0))
            (call $spawn
              (i64.const 0)
              (i64.const 0) (i64.const 0) (i64.const 0)
              (i64.const 1) (i64.const 1) (i64.const 1)
              (i64.const 0) (i64.const 0) (i64.const 0)
              (i32.const 1))))
        "#,
    );
    let mut instance = sandbox.instantiate(&module).expect("instantiate");
    let error = instance.on_load().expect_err("hook must fail");
    assert!(
        matches!(error, WasmError::InvalidArgument(_)),
        "unexpected error: {error:?}"
    );
    assert!(instance.is_disabled());
    assert_eq!(instance.on_tick(1), Err(WasmError::Disabled));
    // No partial command list exists to apply: the only observable result is the error.
    let mut world = World::default();
    world.zone_mut(1);
    assert_eq!(world.bodies().count(), 0);
}

// -------------------------------------------------------------------------------------------
// Store limiter: memory and table limits
// -------------------------------------------------------------------------------------------

#[test]
fn memory_grow_is_denied_by_the_store_limiter() {
    // Memory starts at 1 page. First grow by 1 page succeeds (returns 1, size 2); the
    // second grow would reach 3 pages, is denied by the limiter and returns -1 (no trap).
    let source = r#"
        (module
          (import "trit" "emit_signal" (func $emit (param i32 i32)))
          (memory (export "memory") 1)
          (data (i32.const 0) "denied")
          (data (i32.const 16) "corrupt")
          (func (export "on_tick") (param $tick i64)
            (local $first i32)
            (local $second i32)
            (local.set $first (memory.grow (i32.const 1)))
            (local.set $second (memory.grow (i32.const 1)))
            (if (i32.eq (memory.size) (i32.const 2))
              (then
                (if (i32.and
                      (i32.eq (local.get $first) (i32.const 1))
                      (i32.eq (local.get $second) (i32.const -1)))
                  (then (call $emit (i32.const 0) (i32.const 6)))
                  (else (call $emit (i32.const 16) (i32.const 7)))))
              (else (call $emit (i32.const 16) (i32.const 7))))))
    "#;
    let sandbox = sandbox_with(WasmConfig {
        max_memory_pages: 2,
        ..WasmConfig::default()
    });
    let module = load_source(&sandbox, "grow", source);
    let mut instance = sandbox.instantiate(&module).expect("instantiate");
    assert_eq!(
        instance.on_tick(0),
        Ok(vec![Command::EmitSignal("denied".to_owned())])
    );
    assert!(!instance.is_disabled());

    // Growing to exactly the limit is allowed.
    let sandbox = sandbox_with(WasmConfig {
        max_memory_pages: 2,
        ..WasmConfig::default()
    });
    let module = load_source(
        &sandbox,
        "grow_exact",
        r#"
        (module
          (import "trit" "emit_signal" (func $emit (param i32 i32)))
          (memory (export "memory") 1)
          (data (i32.const 0) "grown")
          (data (i32.const 8) "bad")
          (func (export "on_tick") (param $tick i64)
            (local $r i32)
            (local.set $r (memory.grow (i32.const 1)))
            (if (i32.and
                  (i32.eq (local.get $r) (i32.const 1))
                  (i32.eq (memory.size) (i32.const 2)))
              (then (call $emit (i32.const 0) (i32.const 5)))
              (else (call $emit (i32.const 8) (i32.const 3))))))
        "#,
    );
    let mut instance = sandbox.instantiate(&module).expect("instantiate");
    assert_eq!(
        instance.on_tick(0),
        Ok(vec![Command::EmitSignal("grown".to_owned())])
    );
    assert!(!instance.is_disabled());
}

#[test]
fn initial_memory_or_table_above_limits_fails_instantiation() {
    let sandbox = sandbox();
    // Default limit is 64 pages: a 65-page memory is rejected at instantiation.
    let module = load_source(
        &sandbox,
        "too_much_memory",
        r#"(module (memory (export "memory") 65))"#,
    );
    assert!(matches!(
        sandbox.instantiate(&module),
        Err(WasmError::Instantiate(_))
    ));

    let tight = sandbox_with(WasmConfig {
        max_memory_pages: 1,
        ..WasmConfig::default()
    });
    let module = load_source(
        &tight,
        "two_pages",
        r#"(module (memory (export "memory") 2))"#,
    );
    assert!(matches!(
        tight.instantiate(&module),
        Err(WasmError::Instantiate(_))
    ));
    let module = load_source(
        &tight,
        "one_page",
        r#"(module (memory (export "memory") 1))"#,
    );
    assert!(tight.instantiate(&module).is_ok());

    // Tables are limited by table elements too.
    let tight = sandbox_with(WasmConfig {
        max_table_elements: 4,
        ..WasmConfig::default()
    });
    let module = load_source(&tight, "big_table", r#"(module (table 8 funcref))"#);
    assert!(matches!(
        tight.instantiate(&module),
        Err(WasmError::Instantiate(_))
    ));
    let module = load_source(&tight, "fits_table", r#"(module (table 4 funcref))"#);
    assert!(tight.instantiate(&module).is_ok());
}

#[test]
fn table_grow_is_denied_by_the_store_limiter() {
    let sandbox = sandbox_with(WasmConfig {
        max_table_elements: 4,
        ..WasmConfig::default()
    });
    let module = load_source(
        &sandbox,
        "table_grow",
        r#"
        (module
          (import "trit" "emit_signal" (func $emit (param i32 i32)))
          (memory (export "memory") 1)
          (table $t 1 funcref)
          (data (i32.const 0) "denied")
          (data (i32.const 8) "grown")
          (func $dummy)
          (elem declare func $dummy)
          (func (export "on_tick") (param $tick i64)
            (local $r i32)
            (local.set $r (table.grow $t (ref.func $dummy) (i32.const 100)))
            (if (i32.eq (local.get $r) (i32.const -1))
              (then (call $emit (i32.const 0) (i32.const 6)))
              (else (call $emit (i32.const 8) (i32.const 5))))))
        "#,
    );
    let mut instance = sandbox.instantiate(&module).expect("instantiate");
    assert_eq!(
        instance.on_tick(0),
        Ok(vec![Command::EmitSignal("denied".to_owned())])
    );
    assert!(!instance.is_disabled());
}

// -------------------------------------------------------------------------------------------
// Import whitelist
// -------------------------------------------------------------------------------------------

fn load_forbidden(
    sandbox: &WasmSandbox,
    source: &str,
    expected_module: &str,
    expected_name: &str,
) -> WasmError {
    let bytes = wat(source);
    let error = match sandbox.load("bad", &bytes) {
        Err(error) => error,
        Ok(_) => {
            panic!("expected forbidden import `{expected_module}`.`{expected_name}` to be rejected")
        }
    };
    match &error {
        WasmError::ForbiddenImport {
            module,
            name,
            reason,
        } => {
            assert_eq!(module, expected_module, "unexpected module in {error:?}");
            assert_eq!(name, expected_name, "unexpected name in {error:?}");
            assert!(!reason.is_empty(), "reason must explain the rejection");
        }
        other => panic!("expected ForbiddenImport, got {other:?}"),
    }
    error
}

#[test]
fn only_exact_trit_host_functions_are_importable() {
    let sandbox = sandbox();

    // Foreign modules: WASI, env, wrong case.
    load_forbidden(
        &sandbox,
        r#"(module (import "wasi_snapshot_preview1" "proc_exit" (func (param i32))))"#,
        "wasi_snapshot_preview1",
        "proc_exit",
    );
    load_forbidden(
        &sandbox,
        r#"(module (import "wasi_snapshot_preview1" "fd_write" (func (param i32 i32 i32 i32) (result i32))))"#,
        "wasi_snapshot_preview1",
        "fd_write",
    );
    load_forbidden(
        &sandbox,
        r#"(module (import "env" "abort" (func)))"#,
        "env",
        "abort",
    );
    load_forbidden(
        &sandbox,
        r#"(module (import "Trit" "despawn" (func (param i64 i64))))"#,
        "Trit",
        "despawn",
    );

    // Unknown function under the allowed module name.
    load_forbidden(
        &sandbox,
        r#"(module (import "trit" "log" (func (param i32))))"#,
        "trit",
        "log",
    );
    load_forbidden(
        &sandbox,
        r#"(module (import "trit" "spawn" (func)))"#,
        "trit",
        "spawn",
    );

    // Non-function imports are rejected even under "trit" and with a valid function name.
    load_forbidden(
        &sandbox,
        r#"(module (import "env" "memory" (memory 1)))"#,
        "env",
        "memory",
    );
    load_forbidden(
        &sandbox,
        r#"(module (import "trit" "despawn" (memory 1)))"#,
        "trit",
        "despawn",
    );
    load_forbidden(
        &sandbox,
        r#"(module (import "trit" "spawn_box" (global i32)))"#,
        "trit",
        "spawn_box",
    );
    load_forbidden(
        &sandbox,
        r#"(module (import "trit" "emit_signal" (table 1 funcref)))"#,
        "trit",
        "emit_signal",
    );

    // Signature mismatches: wrong arity, wrong types, wrong order, extra results.
    let mismatches = [
        (
            r#"(module (import "trit" "despawn" (func (param i64))))"#,
            "despawn",
        ),
        (r#"(module (import "trit" "despawn" (func)))"#, "despawn"),
        (
            r#"(module (import "trit" "despawn" (func (param i32 i64))))"#,
            "despawn",
        ),
        (
            r#"(module (import "trit" "despawn" (func (param i64 i64) (result i32))))"#,
            "despawn",
        ),
        (
            r#"(module (import "trit" "spawn_box" (func (param i64 i64 i64 i64 i64 i64 i64 i64 i64 i64 i64))))"#,
            "spawn_box",
        ),
        (
            r#"(module (import "trit" "spawn_box" (func (param i64 i64 i64 i64 i64 i64 i64 i64 i64 i64 i32 i32))))"#,
            "spawn_box",
        ),
        (
            r#"(module (import "trit" "spawn_box" (func (param i32 i64 i64 i64 i64 i64 i64 i64 i64 i64 i32))))"#,
            "spawn_box",
        ),
        (
            r#"(module (import "trit" "teleport" (func (param i64 i64 i64 i64 i32))))"#,
            "teleport",
        ),
        (
            r#"(module (import "trit" "teleport" (func (param i64 i64 i64 i64 i64 i64))))"#,
            "teleport",
        ),
        (
            r#"(module (import "trit" "set_velocity" (func (param i64 i64 i32 i64 i64))))"#,
            "set_velocity",
        ),
        (
            r#"(module (import "trit" "set_velocity" (func (param i64 i64 i64 i64 i64) (result i64))))"#,
            "set_velocity",
        ),
        (
            r#"(module (import "trit" "emit_signal" (func (param i64 i64))))"#,
            "emit_signal",
        ),
        (
            r#"(module (import "trit" "emit_signal" (func (param i32 i64))))"#,
            "emit_signal",
        ),
        (
            r#"(module (import "trit" "emit_signal" (func (param i32))))"#,
            "emit_signal",
        ),
        (
            r#"(module (import "trit" "emit_signal" (func (param i32 i32) (result i32))))"#,
            "emit_signal",
        ),
    ];
    for (source, name) in mismatches {
        let error = load_forbidden(&sandbox, source, "trit", name);
        if let WasmError::ForbiddenImport { reason, .. } = &error {
            assert!(
                reason.contains("signature"),
                "mismatch reason should mention the signature: {reason}"
            );
        }
    }

    // All five exact imports together are accepted (and memory is exported for emit_signal).
    let module = load_source(
        &sandbox,
        "all_imports",
        r#"
        (module
          (import "trit" "spawn_box" (func (param i64 i64 i64 i64 i64 i64 i64 i64 i64 i64 i32)))
          (import "trit" "despawn" (func (param i64 i64)))
          (import "trit" "teleport" (func (param i64 i64 i64 i64 i64)))
          (import "trit" "set_velocity" (func (param i64 i64 i64 i64 i64)))
          (import "trit" "emit_signal" (func (param i32 i32)))
          (memory (export "memory") 1))
        "#,
    );
    assert!(module.has_memory());
    assert!(sandbox.instantiate(&module).is_ok());
}

#[test]
fn huge_import_names_are_reported_with_bounded_detail() {
    let sandbox = sandbox();
    let long_name = "n".repeat(4_096);
    let source = format!(r#"(module (import "trit" "{long_name}" (func)))"#);
    let expected = format!("{}...", "n".repeat(96));
    let error = load_forbidden(&sandbox, &source, "trit", &expected);
    if let WasmError::ForbiddenImport {
        module,
        name,
        reason,
    } = &error
    {
        assert_eq!(module.len(), 4);
        assert_eq!(name.len(), 99);
        assert!(reason.len() <= 163);
    }
}

// -------------------------------------------------------------------------------------------
// Export validation
// -------------------------------------------------------------------------------------------

fn load_invalid_export(sandbox: &WasmSandbox, source: &str, expected_name: &str) {
    let bytes = wat(source);
    let error = match sandbox.load("bad", &bytes) {
        Err(error) => error,
        Ok(_) => panic!("expected invalid export `{expected_name}` to be rejected"),
    };
    match &error {
        WasmError::InvalidExport { name, detail } => {
            assert_eq!(name, expected_name, "unexpected export name in {error:?}");
            assert!(!detail.is_empty(), "detail must explain the rejection");
        }
        other => panic!("expected InvalidExport, got {other:?}"),
    }
}

#[test]
fn exports_are_validated_statically() {
    let sandbox = sandbox();

    // emit_signal imported: exported internal memory named `memory` is required.
    load_invalid_export(
        &sandbox,
        r#"(module (import "trit" "emit_signal" (func (param i32 i32))) (memory 1))"#,
        "memory",
    );
    load_invalid_export(
        &sandbox,
        r#"(module (import "trit" "emit_signal" (func (param i32 i32))) (memory (export "mem") 1))"#,
        "memory",
    );
    load_invalid_export(
        &sandbox,
        r#"(module (import "trit" "emit_signal" (func (param i32 i32))) (func (export "memory")))"#,
        "memory",
    );
    load_invalid_export(
        &sandbox,
        r#"(module (import "trit" "emit_signal" (func (param i32 i32))) (global (export "memory") i32 (i32.const 0)))"#,
        "memory",
    );

    // Hook signatures.
    load_invalid_export(
        &sandbox,
        r#"(module (func (export "on_load") (param i32)))"#,
        "on_load",
    );
    load_invalid_export(
        &sandbox,
        r#"(module (func (export "on_load") (result i32) (i32.const 0)))"#,
        "on_load",
    );
    load_invalid_export(
        &sandbox,
        r#"(module (memory (export "on_load") 1))"#,
        "on_load",
    );
    load_invalid_export(&sandbox, r#"(module (func (export "on_tick")))"#, "on_tick");
    load_invalid_export(
        &sandbox,
        r#"(module (func (export "on_tick") (param i32)))"#,
        "on_tick",
    );
    load_invalid_export(
        &sandbox,
        r#"(module (func (export "on_tick") (param i64) (result i32) (i32.const 0)))"#,
        "on_tick",
    );
    load_invalid_export(
        &sandbox,
        r#"(module (global (export "on_tick") i32 (i32.const 0)))"#,
        "on_tick",
    );
    load_invalid_export(
        &sandbox,
        r#"(module (import "trit" "set_velocity" (func (param i64 i64 i64 i64 i64))) (func (export "on_tick") (param i64 i64)))"#,
        "on_tick",
    );

    // Valid combinations.
    let module = load_source(
        &sandbox,
        "mem_only",
        r#"(module (memory (export "memory") 1))"#,
    );
    assert!(module.has_memory());
    assert!(!module.has_on_load());
    assert!(!module.has_on_tick());

    let module = load_source(
        &sandbox,
        "helper",
        r#"(module (func (export "helper") (result i32) (i32.const 1)))"#,
    );
    assert!(!module.has_memory());
    assert!(sandbox.instantiate(&module).is_ok());

    // Additional exports alongside hooks are allowed.
    let module = load_source(
        &sandbox,
        "extra",
        r#"
        (module
          (import "trit" "emit_signal" (func (param i32 i32)))
          (memory (export "memory") 1)
          (func (export "helper") (result i32) (i32.const 1))
          (global (export "g") i32 (i32.const 2))
          (func (export "on_load"))
          (func (export "on_tick") (param i64)))
        "#,
    );
    assert!(module.has_memory());
    assert!(module.has_on_load());
    assert!(module.has_on_tick());
    let mut instance = sandbox.instantiate(&module).expect("instantiate");
    assert_eq!(instance.on_load(), Ok(Vec::new()));
    assert_eq!(instance.on_tick(3), Ok(Vec::new()));

    // emit_signal imported without a memory export is rejected even if no hook calls it.
    load_invalid_export(
        &sandbox,
        r#"(module (import "trit" "emit_signal" (func (param i32 i32))))"#,
        "memory",
    );
}

// -------------------------------------------------------------------------------------------
// Malformed input, size limits and module names
// -------------------------------------------------------------------------------------------

#[test]
fn corrupt_truncated_and_oversized_modules_are_rejected() {
    let sandbox = sandbox();

    // Not binary Wasm at all (empty, garbage, WAT text, bad header, bad version).
    assert!(matches!(sandbox.load("x", b""), Err(WasmError::Compile(_))));
    assert!(matches!(
        sandbox.load("x", b"not wasm at all"),
        Err(WasmError::Compile(_))
    ));
    assert!(matches!(
        sandbox.load("x", b"(module)"),
        Err(WasmError::Compile(_))
    ));
    assert!(matches!(
        sandbox.load("x", b"\0asm"),
        Err(WasmError::Compile(_))
    ));
    assert!(matches!(
        sandbox.load("x", b"\0asm\x09\x00\x00\x00"),
        Err(WasmError::Compile(_))
    ));

    // Truncations of a valid module must fail with a bounded Compile message.
    let full = wat(r#"(module (func (export "on_load") (nop) (nop)))"#);
    assert!(full.len() > 10);
    let cuts = [9, full.len() / 2, full.len() - 1];
    for cut in cuts {
        assert!(cut > 8 && cut < full.len(), "cut {cut} out of range");
        let error = match sandbox.load("cut", &full[..cut]) {
            Err(error) => error,
            Ok(_) => panic!("truncated wasm at {cut} bytes must not load"),
        };
        match &error {
            WasmError::Compile(message) => {
                assert!(!message.is_empty());
                assert!(
                    message.len() <= 163,
                    "compile detail not bounded: {}",
                    message.len()
                );
            }
            other => panic!("expected Compile, got {other:?}"),
        }
    }

    // Oversized module bytes.
    let bytes = wat(r#"(module (memory (export "memory") 1))"#);
    let max = bytes.len() - 1;
    let tight = sandbox_with(WasmConfig {
        max_module_bytes: max,
        ..WasmConfig::default()
    });
    match tight.load("big", &bytes) {
        Err(WasmError::ModuleTooLarge {
            size,
            max: reported,
        }) => {
            assert_eq!(size, bytes.len());
            assert_eq!(reported, max);
        }
        Err(other) => panic!("expected ModuleTooLarge, got {other:?}"),
        Ok(_) => panic!("oversized module must not load"),
    }
    // Exactly at the limit is accepted.
    let exact = sandbox_with(WasmConfig {
        max_module_bytes: bytes.len(),
        ..WasmConfig::default()
    });
    assert!(exact.load("fits", &bytes).is_ok());
    // Default limit is 4 MiB.
    let big = vec![0u8; DEFAULT_MAX_MODULE_BYTES + 1];
    match sandbox.load("huge", &big) {
        Err(WasmError::ModuleTooLarge { size, max }) => {
            assert_eq!(size, DEFAULT_MAX_MODULE_BYTES + 1);
            assert_eq!(max, DEFAULT_MAX_MODULE_BYTES);
        }
        Err(other) => panic!("expected ModuleTooLarge, got {other:?}"),
        Ok(_) => panic!("oversized module must not load"),
    }
}

#[test]
fn module_names_are_length_checked() {
    let sandbox = sandbox();
    let empty_module = wat("(module)");

    match sandbox.load("", &empty_module) {
        Err(WasmError::InvalidName { len, max }) => {
            assert_eq!(len, 0);
            assert_eq!(max, 64);
        }
        Err(other) => panic!("expected InvalidName, got {other:?}"),
        Ok(_) => panic!("empty module name must be rejected"),
    }

    let too_long = "a".repeat(65);
    match sandbox.load(too_long.clone(), &empty_module) {
        Err(WasmError::InvalidName { len, max }) => {
            assert_eq!(len, 65);
            assert_eq!(max, 64);
        }
        Err(other) => panic!("expected InvalidName, got {other:?}"),
        Ok(_) => panic!("long module name must be rejected"),
    }

    let exact = "a".repeat(64);
    assert!(sandbox.load(exact, &empty_module).is_ok());

    // Multi-byte names count bytes, not characters.
    let tight = sandbox_with(WasmConfig {
        max_module_name_bytes: 4,
        ..WasmConfig::default()
    });
    match tight.load("héllo", &empty_module) {
        Err(WasmError::InvalidName { len, max }) => {
            assert_eq!(len, 6);
            assert_eq!(max, 4);
        }
        Err(other) => panic!("expected InvalidName, got {other:?}"),
        Ok(_) => panic!("too long multi-byte name must be rejected"),
    }
}

// -------------------------------------------------------------------------------------------
// start function
// -------------------------------------------------------------------------------------------

#[test]
fn start_function_is_bounded_by_fuel_and_limits() {
    let tight = sandbox_with(WasmConfig {
        fuel_per_hook: 2_000,
        ..WasmConfig::default()
    });

    // Infinite loop in start is cut off by the fuel budget.
    let module = load_source(
        &tight,
        "spin_start",
        r#"
        (module
          (func $spin (loop $forever (br $forever)))
          (start $spin))
        "#,
    );
    match tight.instantiate(&module) {
        Err(WasmError::OutOfFuel { limit }) => assert_eq!(limit, 2_000),
        Err(other) => panic!("expected OutOfFuel, got {other:?}"),
        Ok(_) => panic!("spinning start must not instantiate"),
    }

    // A start function calling a host import with invalid arguments fails instantiation.
    let module = load_source(
        &tight,
        "bad_start",
        r#"
        (module
          (import "trit" "despawn" (func $despawn (param i64 i64)))
          (func $init (call $despawn (i64.const 0) (i64.const 0)))
          (start $init))
        "#,
    );
    match tight.instantiate(&module) {
        Err(WasmError::InvalidArgument(_)) => {}
        Err(other) => panic!("expected InvalidArgument from start, got {other:?}"),
        Ok(_) => panic!("bad start must not instantiate"),
    }

    // A trapping start function fails instantiation with Instantiate.
    let module = load_source(
        &tight,
        "trap_start",
        r#"(module (func $init unreachable) (start $init))"#,
    );
    assert!(matches!(
        tight.instantiate(&module),
        Err(WasmError::Instantiate(_))
    ));

    // A finite start function is allowed; commands it emits are discarded and hook fuel is reset.
    let full = sandbox();
    let module = load_source(
        &full,
        "start_emit",
        r#"
        (module
          (import "trit" "emit_signal" (func $emit (param i32 i32)))
          (memory (export "memory") 1)
          (data (i32.const 0) "start")
          (data (i32.const 8) "loaded")
          (func $init (call $emit (i32.const 0) (i32.const 5)))
          (start $init)
          (func (export "on_load") (call $emit (i32.const 8) (i32.const 6))))
        "#,
    );
    let mut instance = full.instantiate(&module).expect("instantiate");
    assert_eq!(
        instance.fuel_remaining().expect("fuel"),
        DEFAULT_FUEL_PER_HOOK
    );
    assert_eq!(
        instance.on_load(),
        Ok(vec![Command::EmitSignal("loaded".to_owned())])
    );
    assert!(!instance.is_disabled());
}

// -------------------------------------------------------------------------------------------
// Traps and cross-sandbox safety
// -------------------------------------------------------------------------------------------

#[test]
fn wasm_traps_disable_the_instance_and_drop_commands() {
    let sandbox = sandbox();

    // `unreachable` after a staged command: Err(Trap), command dropped, disabled.
    let module = load_source(
        &sandbox,
        "unreachable",
        r#"
        (module
          (import "trit" "emit_signal" (func $emit (param i32 i32)))
          (memory (export "memory") 1)
          (data (i32.const 0) "staged")
          (func (export "on_load")
            (call $emit (i32.const 0) (i32.const 6))
            unreachable))
        "#,
    );
    let mut instance = sandbox.instantiate(&module).expect("instantiate");
    let error = instance.on_load().expect_err("must trap");
    assert!(matches!(error, WasmError::Trap(_)), "unexpected: {error:?}");
    assert!(instance.is_disabled());
    assert_eq!(instance.on_load(), Err(WasmError::Disabled));
    assert_eq!(instance.on_tick(1), Err(WasmError::Disabled));

    // Division by zero.
    let module = load_source(
        &sandbox,
        "div_zero",
        r#"
        (module
          (func (export "on_tick") (param i64)
            (drop (i32.div_s (i32.const 1) (i32.const 0)))))
        "#,
    );
    let mut instance = sandbox.instantiate(&module).expect("instantiate");
    let error = instance.on_tick(0).expect_err("must trap");
    assert!(matches!(error, WasmError::Trap(_)), "unexpected: {error:?}");
    assert!(instance.is_disabled());
    assert_eq!(instance.on_tick(1), Err(WasmError::Disabled));

    // Out-of-bounds linear memory access inside Wasm.
    let module = load_source(
        &sandbox,
        "oob",
        r#"
        (module
          (memory 1)
          (func (export "on_load") (drop (i32.load (i32.const 70000)))))
        "#,
    );
    let mut instance = sandbox.instantiate(&module).expect("instantiate");
    let error = instance.on_load().expect_err("must trap");
    assert!(matches!(error, WasmError::Trap(_)), "unexpected: {error:?}");
    assert!(instance.is_disabled());
    assert_eq!(instance.on_load(), Err(WasmError::Disabled));
}

#[test]
fn a_module_from_another_sandbox_is_rejected_without_panicking() {
    let first = sandbox();
    let second = sandbox();
    let module = load_source(&first, "m", "(module)");
    assert!(matches!(
        second.instantiate(&module),
        Err(WasmError::Instantiate(_))
    ));
    assert!(first.instantiate(&module).is_ok());
}

// -------------------------------------------------------------------------------------------
// Tick values and determinism
// -------------------------------------------------------------------------------------------

#[test]
fn tick_is_passed_through_unchanged_for_any_i64() {
    let sandbox = sandbox();
    let module = load_source(
        &sandbox,
        "ticks",
        r#"
        (module
          (import "trit" "emit_signal" (func $emit (param i32 i32)))
          (memory (export "memory") 1)
          (data (i32.const 0) "min")
          (data (i32.const 4) "max")
          (data (i32.const 8) "zero")
          (data (i32.const 16) "neg")
          (func (export "on_tick") (param $tick i64)
            (if (i64.eq (local.get $tick) (i64.const -9223372036854775808))
              (then (call $emit (i32.const 0) (i32.const 3))))
            (if (i64.eq (local.get $tick) (i64.const 9223372036854775807))
              (then (call $emit (i32.const 4) (i32.const 3))))
            (if (i64.eq (local.get $tick) (i64.const 0))
              (then (call $emit (i32.const 8) (i32.const 4))))
            (if (i64.eq (local.get $tick) (i64.const -1))
              (then (call $emit (i32.const 16) (i32.const 3))))))
        "#,
    );
    let mut instance = sandbox.instantiate(&module).expect("instantiate");
    let sig = |text: &str| Ok(vec![Command::EmitSignal(text.to_owned())]);
    assert_eq!(instance.on_tick(i64::MIN), sig("min"));
    assert_eq!(instance.on_tick(i64::MAX), sig("max"));
    assert_eq!(instance.on_tick(0), sig("zero"));
    assert_eq!(instance.on_tick(-1), sig("neg"));
    assert_eq!(instance.on_tick(12_345), Ok(Vec::new()));
    assert!(!instance.is_disabled());
}

fn run_sequence(
    sandbox: &WasmSandbox,
    module: &WasmModule,
    ticks: &[i64],
) -> (Vec<Vec<Command>>, Vec<u64>) {
    let mut instance = sandbox.instantiate(module).expect("instantiate");
    let mut commands = Vec::new();
    let mut fuel = Vec::new();
    commands.push(instance.on_load().expect("on_load"));
    fuel.push(instance.fuel_remaining().expect("fuel"));
    for &tick in ticks {
        commands.push(instance.on_tick(tick).expect("on_tick"));
        fuel.push(instance.fuel_remaining().expect("fuel"));
    }
    (commands, fuel)
}

#[test]
fn execution_is_fully_deterministic() {
    let source = r#"
        (module
          (import "trit" "emit_signal" (func $emit (param i32 i32)))
          (import "trit" "spawn_box" (func $spawn (param i64 i64 i64 i64 i64 i64 i64 i64 i64 i64 i32)))
          (import "trit" "teleport" (func $teleport (param i64 i64 i64 i64 i64)))
          (memory (export "memory") 1)
          (data (i32.const 0) "det")
          (func $compute (param $tick i64) (result i64)
            (local $i i64) (local $acc i64)
            (local.set $i (i64.const 0))
            (loop $l
              (local.set $acc (i64.add (local.get $acc) (i64.mul (local.get $i) (local.get $tick))))
              (local.set $i (i64.add (local.get $i) (i64.const 1)))
              (br_if $l (i64.lt_u (local.get $i) (i64.const 20))))
            (local.get $acc))
          (func (export "on_load")
            (call $spawn (i64.const 1) (i64.const 0) (i64.const 100) (i64.const 0)
              (i64.const 10) (i64.const 10) (i64.const 10)
              (i64.const 0) (i64.const 0) (i64.const 0) (i32.const 7)))
          (func (export "on_tick") (param $tick i64)
            (local $v i64)
            (local.set $v (call $compute (local.get $tick)))
            (call $teleport (i64.const 1) (i64.const 0) (local.get $v) (i64.const 0) (i64.const 0))
            (if (i64.lt_s (local.get $v) (i64.const 0))
              (then (call $emit (i32.const 0) (i32.const 3)))
              (else (call $emit (i32.const 0) (i32.const 2))))))
    "#;
    let ticks = [0i64, 1, -1, 7, i64::MIN, i64::MAX];

    let first_sandbox = sandbox();
    let module = load_source(&first_sandbox, "det", source);
    let (first_commands, first_fuel) = run_sequence(&first_sandbox, &module, &ticks);
    // Two hooks per tick value: teleport + emit_signal; on_load emits one spawn_box.
    assert_eq!(first_commands.first().map(Vec::len), Some(1));
    for commands in first_commands.iter().skip(1) {
        assert_eq!(commands.len(), 2, "each tick emits teleport + signal");
    }

    // Same sandbox, fresh instance from the same compiled module.
    let (second_commands, second_fuel) = run_sequence(&first_sandbox, &module, &ticks);
    assert_eq!(first_commands, second_commands);
    assert_eq!(first_fuel, second_fuel);

    // A separate sandbox with the same configuration and bytes.
    let other_sandbox = sandbox();
    let other_module = load_source(&other_sandbox, "det", source);
    let (third_commands, third_fuel) = run_sequence(&other_sandbox, &other_module, &ticks);
    assert_eq!(first_commands, third_commands);
    assert_eq!(first_fuel, third_fuel);

    // Tick 0 emits the non-negative branch and tick 1 changes the teleport target.
    assert_eq!(
        first_commands[1],
        vec![
            Command::Teleport {
                zone: 1,
                body: 0,
                center_mm: [0, 0, 0],
            },
            Command::EmitSignal("de".to_owned()),
        ]
    );
}

// -------------------------------------------------------------------------------------------
// Config validation
// -------------------------------------------------------------------------------------------

#[test]
fn config_defaults_getters_and_validation() {
    let defaults = WasmConfig::default();
    assert_eq!(defaults.max_module_bytes, 4 * 1024 * 1024);
    assert_eq!(defaults.max_module_bytes(), DEFAULT_MAX_MODULE_BYTES);
    assert_eq!(defaults.max_memory_pages, 64);
    assert_eq!(defaults.max_memory_pages(), DEFAULT_MAX_MEMORY_PAGES);
    assert_eq!(defaults.max_memory_bytes(), 64 * WASM_PAGE_BYTES);
    assert_eq!(defaults.max_memory_bytes(), 4 * 1024 * 1024);
    assert_eq!(defaults.max_table_elements, 1024);
    assert_eq!(defaults.max_table_elements(), DEFAULT_MAX_TABLE_ELEMENTS);
    assert_eq!(defaults.fuel_per_hook, 100_000);
    assert_eq!(defaults.fuel_per_hook(), DEFAULT_FUEL_PER_HOOK);
    assert_eq!(defaults.max_commands_per_hook, 1024);
    assert_eq!(
        defaults.max_commands_per_hook(),
        DEFAULT_MAX_COMMANDS_PER_HOOK
    );
    assert_eq!(defaults.max_signal_bytes, 1024);
    assert_eq!(defaults.max_signal_bytes(), DEFAULT_MAX_SIGNAL_BYTES);
    assert_eq!(defaults.max_module_name_bytes, 64);
    assert_eq!(
        defaults.max_module_name_bytes(),
        DEFAULT_MAX_MODULE_NAME_BYTES
    );
    assert_eq!(WasmConfig::new(), defaults);
    defaults.validate().expect("defaults are valid");

    let alias: WasmSandboxConfig = WasmSandboxConfig::new();
    assert_eq!(alias, defaults);
    assert_eq!(sandbox().config(), &defaults);

    // Every field rejects 0 and anything above its hard cap; errors name the field.
    let zero_cases: [(&str, WasmConfig); 7] = [
        (
            "max_module_bytes",
            WasmConfig {
                max_module_bytes: 0,
                ..WasmConfig::default()
            },
        ),
        (
            "max_memory_pages",
            WasmConfig {
                max_memory_pages: 0,
                ..WasmConfig::default()
            },
        ),
        (
            "max_table_elements",
            WasmConfig {
                max_table_elements: 0,
                ..WasmConfig::default()
            },
        ),
        (
            "fuel_per_hook",
            WasmConfig {
                fuel_per_hook: 0,
                ..WasmConfig::default()
            },
        ),
        (
            "max_commands_per_hook",
            WasmConfig {
                max_commands_per_hook: 0,
                ..WasmConfig::default()
            },
        ),
        (
            "max_signal_bytes",
            WasmConfig {
                max_signal_bytes: 0,
                ..WasmConfig::default()
            },
        ),
        (
            "max_module_name_bytes",
            WasmConfig {
                max_module_name_bytes: 0,
                ..WasmConfig::default()
            },
        ),
    ];
    for (field, config) in zero_cases {
        let error = config.validate().expect_err("zero limit must fail");
        match &error {
            WasmError::InvalidConfig(message) => {
                assert!(
                    message.contains(field),
                    "missing field name {field}: {message}"
                );
            }
            other => panic!("expected InvalidConfig, got {other:?}"),
        }
        assert!(matches!(
            WasmSandbox::new(config),
            Err(WasmError::InvalidConfig(_))
        ));
    }

    let huge_cases: [(&str, WasmConfig); 7] = [
        (
            "max_module_bytes",
            WasmConfig {
                max_module_bytes: HARD_MAX_MODULE_BYTES + 1,
                ..WasmConfig::default()
            },
        ),
        (
            "max_memory_pages",
            WasmConfig {
                max_memory_pages: HARD_MAX_MEMORY_PAGES + 1,
                ..WasmConfig::default()
            },
        ),
        (
            "max_table_elements",
            WasmConfig {
                max_table_elements: HARD_MAX_TABLE_ELEMENTS + 1,
                ..WasmConfig::default()
            },
        ),
        (
            "fuel_per_hook",
            WasmConfig {
                fuel_per_hook: HARD_MAX_FUEL_PER_HOOK + 1,
                ..WasmConfig::default()
            },
        ),
        (
            "max_commands_per_hook",
            WasmConfig {
                max_commands_per_hook: HARD_MAX_COMMANDS_PER_HOOK + 1,
                ..WasmConfig::default()
            },
        ),
        (
            "max_signal_bytes",
            WasmConfig {
                max_signal_bytes: HARD_MAX_SIGNAL_BYTES + 1,
                ..WasmConfig::default()
            },
        ),
        (
            "max_module_name_bytes",
            WasmConfig {
                max_module_name_bytes: HARD_MAX_MODULE_NAME_BYTES + 1,
                ..WasmConfig::default()
            },
        ),
    ];
    for (field, config) in huge_cases {
        let error = config.validate().expect_err("absurd limit must fail");
        match &error {
            WasmError::InvalidConfig(message) => {
                assert!(
                    message.contains(field),
                    "missing field name {field}: {message}"
                );
            }
            other => panic!("expected InvalidConfig, got {other:?}"),
        }
        assert!(matches!(
            WasmSandbox::new(config),
            Err(WasmError::InvalidConfig(_))
        ));
    }

    // Limits of exactly 1 and exactly the hard caps are accepted.
    let minimal = WasmConfig {
        max_module_bytes: 1,
        max_memory_pages: 1,
        max_table_elements: 1,
        fuel_per_hook: 1,
        max_commands_per_hook: 1,
        max_signal_bytes: 1,
        max_module_name_bytes: 1,
    };
    minimal.validate().expect("minimum limits are valid");
    assert!(WasmSandbox::new(minimal).is_ok());

    let maxed = WasmConfig {
        max_module_bytes: HARD_MAX_MODULE_BYTES,
        max_memory_pages: HARD_MAX_MEMORY_PAGES,
        max_table_elements: HARD_MAX_TABLE_ELEMENTS,
        fuel_per_hook: HARD_MAX_FUEL_PER_HOOK,
        max_commands_per_hook: HARD_MAX_COMMANDS_PER_HOOK,
        max_signal_bytes: HARD_MAX_SIGNAL_BYTES,
        max_module_name_bytes: HARD_MAX_MODULE_NAME_BYTES,
    };
    maxed.validate().expect("hard-cap limits are valid");
    assert!(WasmSandbox::new(maxed).is_ok());
}
