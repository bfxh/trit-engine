//! Cross-crate integration: `trit-anim` playback driven by the generic scene
//! runtime's fixed-step schedule, including atomic rollback on a later failure.

use trit_anim::{
    AnimationClip, AnimationPlayer, Interpolation, Keyframe, KeyframeValue, LoopMode, Marker,
    PlayOptions, Track, TrackProperty, TrackTarget, DEFAULT_SPEED_Q16,
};
use trit_scene::{ComponentValue, Scene, Transform, Q30_ONE};
use trit_scene_runtime::{Order, SceneRuntime, Stage, System, SystemContext, SystemError};

struct AnimationSystem {
    player: AnimationPlayer,
}

impl System for AnimationSystem {
    fn run(&mut self, ctx: &mut SystemContext<'_>) -> Result<(), SystemError> {
        let advanced = self.player.advance(ctx.time.delta_ns);
        for marker in &advanced.fired_markers {
            ctx.emit("anim.marker", marker.name.clone())?;
        }
        let report = self
            .player
            .apply(ctx.scene)
            .map_err(|error| SystemError::new(format!("animation apply failed: {error}")))?;
        ctx.emit("anim.applied", report.applied_tracks as i64)?;
        Ok(())
    }
}

fn hero_scene() -> Result<(Scene, trit_scene::EntityId), trit_scene::SceneError> {
    let mut scene = Scene::new();
    let hero = scene.spawn_named("hero")?;
    scene.set_transform(hero, Transform::from_translation([0, 0, 0]))?;
    Ok((scene, hero))
}

fn slide_clip(hero: trit_scene::EntityId) -> Result<AnimationClip, trit_anim::AnimError> {
    let duration = 1_000_000_000;
    AnimationClip::new(
        "slide",
        duration,
        vec![
            Track::new(
                TrackTarget::new(hero, TrackProperty::Translation),
                vec![
                    Keyframe::new(0, KeyframeValue::Vec3i([0, 0, 0]), Interpolation::Linear),
                    Keyframe::new(
                        duration,
                        KeyframeValue::Vec3i([1_000, 0, 0]),
                        Interpolation::EaseInOut,
                    ),
                ],
            ),
            Track::new(
                TrackTarget::new(hero, TrackProperty::Rotation),
                vec![
                    Keyframe::new(
                        0,
                        KeyframeValue::QuatQ30([0, 0, 0, Q30_ONE]),
                        Interpolation::Linear,
                    ),
                    Keyframe::new(
                        duration,
                        KeyframeValue::QuatQ30([0, 0, 759_250_125, 759_250_125]),
                        Interpolation::Linear,
                    ),
                ],
            ),
            Track::new(
                TrackTarget::new(hero, TrackProperty::Component("charge".to_owned())),
                vec![
                    Keyframe::new(0, KeyframeValue::Int(0), Interpolation::Linear),
                    Keyframe::new(duration, KeyframeValue::Int(100), Interpolation::Linear),
                ],
            ),
        ],
        vec![Marker::new(500_000_000, "halfway")],
    )
}

fn animation_system(
    hero: trit_scene::EntityId,
) -> Result<AnimationSystem, Box<dyn std::error::Error>> {
    let mut player = AnimationPlayer::new();
    player.add_clip(slide_clip(hero)?);
    player.play(
        "slide",
        PlayOptions {
            loop_mode: LoopMode::Once,
            fade_ns: 0,
            restart: true,
            speed_q16: DEFAULT_SPEED_Q16,
        },
    )?;
    Ok(AnimationSystem { player })
}

#[test]
fn animation_player_runs_inside_fixed_step_schedule() -> Result<(), Box<dyn std::error::Error>> {
    let (scene, hero) = hero_scene()?;
    let mut runtime = SceneRuntime::new(scene, 100_000_000)?;
    runtime.schedule_mut().add_system(
        Stage::Update,
        "animate",
        Box::new(animation_system(hero)?),
    )?;

    for _ in 0..5 {
        runtime.step()?;
    }

    assert_eq!(runtime.time().tick, 5);
    assert_eq!(runtime.time().elapsed_ns, 500_000_000);
    let saved_scene = runtime.scene();
    let transform = saved_scene.transform(hero)?;
    assert_eq!(transform.translation_mm, [500, 0, 0]);
    // EaseInOut is halfway at t=0.5; a 90-degree Z rotation is 45 degrees there.
    assert_eq!(transform.rotation_q30[0], 0);
    assert_eq!(transform.rotation_q30[1], 0);
    assert!(
        (transform.rotation_q30[2] - 410_903_207).abs() <= 4,
        "unexpected z quaternion component: {}",
        transform.rotation_q30[2]
    );
    assert!(
        (transform.rotation_q30[3] - 992_008_094).abs() <= 4,
        "unexpected w quaternion component: {}",
        transform.rotation_q30[3]
    );
    assert_eq!(
        saved_scene.get_component(hero, "charge")?,
        Some(&ComponentValue::Int(50))
    );

    // Five `anim.applied` events plus one marker at t = 500 ms.
    let events = runtime.events_mut().take_events();
    assert_eq!(events.len(), 6);
    assert!(events
        .iter()
        .all(|event| event.name == "anim.applied" || event.name == "anim.marker"));
    for tick in 0..=4 {
        assert_eq!(
            events
                .iter()
                .filter(|event| event.name == "anim.applied" && event.tick == tick)
                .count(),
            1,
            "one anim.applied event for tick {tick}"
        );
    }
    let markers: Vec<_> = events
        .iter()
        .filter(|event| event.name == "anim.marker")
        .collect();
    assert_eq!(markers.len(), 1);
    assert_eq!(
        markers[0].payload,
        ComponentValue::Text("halfway".to_owned())
    );
    assert_eq!(markers[0].tick, 4);
    assert!(events.iter().any(|event| event.name == "anim.applied"));
    assert_eq!(
        events
            .iter()
            .filter(|event| event.name == "anim.applied")
            .count(),
        5
    );

    // The sixth step reaches 600 ms: marker is not fired twice, and the clip
    // continues toward its 1000 ms endpoint.
    runtime.step()?;
    let events = runtime.events_mut().take_events();
    assert_eq!(events.len(), 1, "only anim.applied, marker is not repeated");
    assert_eq!(events[0].name, "anim.applied");
    assert!(runtime.scene().transform(hero)?.translation_mm[0] > 500);
    Ok(())
}

struct FailAfterAnimation;

impl System for FailAfterAnimation {
    fn run(&mut self, _ctx: &mut SystemContext<'_>) -> Result<(), SystemError> {
        Err(SystemError::new("downstream failure"))
    }
}

#[test]
fn failed_downstream_system_rolls_back_animation_changes() -> Result<(), Box<dyn std::error::Error>>
{
    let (scene, hero) = hero_scene()?;
    let mut runtime = SceneRuntime::new(scene, 100_000_000)?;
    runtime.schedule_mut().add_system_with_order(
        Stage::Update,
        "animate",
        Order::default(),
        Box::new(animation_system(hero)?),
    )?;
    runtime.schedule_mut().add_system_with_order(
        Stage::Update,
        "fail",
        Order::default().after("animate"),
        Box::new(FailAfterAnimation),
    )?;

    let error = runtime
        .step()
        .expect_err("downstream system must fail the step");
    let rendered = error.to_string();
    assert!(
        rendered.contains("downstream failure") && rendered.contains("fail"),
        "unexpected error: {rendered}"
    );
    // Scene, components, events and clock are restored to the pre-step state.
    assert_eq!(runtime.time().tick, 0);
    assert_eq!(runtime.time().elapsed_ns, 0);
    assert_eq!(
        runtime.scene().transform(hero)?,
        Transform::from_translation([0, 0, 0])
    );
    assert_eq!(runtime.scene().get_component(hero, "charge")?, None);
    assert!(runtime.events().is_empty());
    assert_eq!(runtime.events().emitted_total(), 0);
    Ok(())
}
