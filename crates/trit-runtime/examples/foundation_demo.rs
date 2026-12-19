use std::error::Error;
use std::fs;
use std::path::PathBuf;

use trit_input::{ActionMap, InputFrame, InputState};
use trit_kernel::prelude::*;
use trit_runtime::{GameState, ResourceCache, Runtime, RuntimeCheckpoint, RuntimeEvent, World};
use trit_view_adapter::HashBackend;
use trit_world::LevelPack;

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> std::io::Result<Self> {
        for index in 0u64.. {
            let path = std::env::temp_dir().join(format!(
                "trit-foundation-demo-{}-{index}",
                std::process::id()
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
        unreachable!()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let scratch = Scratch::new()?;
    let root = scratch.0.join("level");
    let mut pack = LevelPack::new("foundation-demo");
    let asset = pack.add_asset("sample", "assets/sample.bin")?;
    pack.add_world(World::new(1_000))?;
    pack.add_world(World::new(1_000))?;
    pack.save(&root)?;
    fs::create_dir(root.join("assets"))?;
    fs::write(root.join("assets/sample.bin"), [0, 1, 2, 255])?;
    let pack = LevelPack::load(&root)?;
    let mut resources = ResourceCache::new(pack.meta(), &root, 1_024)?;
    let bytes = resources.load(asset)?;
    assert_eq!(&*bytes, &[0, 1, 2, 255]);

    let mut graph = FrameGraph::new();
    let frame = graph.add_root("Universe", FrameKind::Universe)?;
    let mut runtime = Runtime::new(graph, WorldPos::new(frame, Vec3Mm::ZERO), 0.02, 89.0)
        .with_fixed_step_ns(10_000_000)
        .with_state(GameState::Headless)
        .with_level_pack(pack);
    let timer = runtime.schedule_timer(2, Some(2))?;
    let mut actions = ActionMap::new();
    actions.bind_action("forward", [87, 38]);
    actions.bind_axis("horizontal", [87, 38], [65]);
    let mut input = InputState::new();
    let mut backend = HashBackend::default();
    for keys in [&[87][..], &[38][..], &[][..]] {
        let frame = InputFrame::held(keys.iter().copied());
        input.update(&frame);
        actions.update(&input);
        let movement = i64::from(actions.axis("horizontal"));
        runtime.frame_owned_with_input_dt(
            &mut backend,
            frame,
            [0.0; 4],
            asset,
            10_000_000,
            |_, _| {},
            |camera, _, _| {
                camera.local_mm.x += movement * 100;
            },
        )?;
    }
    assert_eq!(runtime.camera().local_mm.x, 200);
    assert!(actions.released("forward"));
    assert_eq!(runtime.tick_count(), 3);
    assert!(runtime
        .drain_events()
        .any(|event| matches!(event, RuntimeEvent::TimerFired { id, .. } if id == timer)));
    let path = scratch.0.join("session.trit");
    runtime.checkpoint().save(&path)?;
    runtime.cancel_timer(timer);
    runtime.restore_checkpoint(RuntimeCheckpoint::load(&path)?)?;
    assert_eq!(runtime.tick_count(), 3);
    assert!(runtime.timer_pending(timer));
    assert!(runtime.held_keys().is_empty());
    assert!(resources.unload(asset));
    assert_eq!(&*bytes, &[0, 1, 2, 255]);
    println!(
        "foundations OK: scenes={} ticks={} camera_x_mm={} timer_restored={} cache_entries={}",
        runtime.scene_count(),
        runtime.tick_count(),
        runtime.camera().local_mm.x,
        runtime.timer_pending(timer),
        resources.len()
    );
    Ok(())
}
