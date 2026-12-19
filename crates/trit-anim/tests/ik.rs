//! IK metadata validation, scene hierarchy checks and `trit-anim-ik 1` codec.

use trit_anim::{
    AnimError, IkChain, IkMetadata, DEFAULT_IK_ITERATIONS, DEFAULT_IK_TOLERANCE_MM, IK_HEADER,
    MAX_IK_CHAINS, MAX_IK_ITERATIONS, MAX_IK_JOINTS, MAX_IK_JOINTS_PER_CHAIN, MIN_IK_ITERATIONS,
};
use trit_scene::{EntityId, Scene};

fn id(raw: u64) -> EntityId {
    EntityId::new(raw).unwrap()
}

fn chain(name: &str, root: u64, joints: &[u64], pole: Option<u64>) -> IkChain {
    let joints: Vec<EntityId> = joints.iter().copied().map(id).collect();
    let effector = *joints.last().expect("non-empty joints");
    let chain = IkChain::new(name, id(root), joints, effector);
    match pole {
        Some(pole) => chain.with_pole(id(pole)),
        None => chain,
    }
}

/// root(1) -> joint(2) -> joint(3) -> effector(4), plus pole(5) and spare(6).
fn hierarchy_scene() -> Scene {
    let mut scene = Scene::new();
    let root = scene.spawn();
    assert_eq!(root, id(1));
    let first = scene.spawn();
    let second = scene.spawn();
    let effector = scene.spawn();
    let pole = scene.spawn();
    let _spare = scene.spawn();
    assert_eq!(
        (first, second, effector, pole),
        (id(2), id(3), id(4), id(5))
    );
    scene.set_parent(first, Some(root)).unwrap();
    scene.set_parent(second, Some(first)).unwrap();
    scene.set_parent(effector, Some(second)).unwrap();
    scene
}

#[test]
fn chain_validation_covers_every_rule() {
    let valid = chain("arm", 1, &[2, 3, 4], Some(5))
        .with_weight(0.5)
        .with_iterations(32)
        .with_tolerance_mm(7);
    assert!(valid.validate().is_ok());
    assert_eq!(valid.iterations, 32);
    assert_eq!(valid.tolerance_mm, 7);
    assert_eq!(valid.pole, Some(id(5)));

    let defaults = chain("plain", 1, &[2, 4], None);
    assert_eq!(defaults.weight, 1.0);
    assert_eq!(defaults.iterations, DEFAULT_IK_ITERATIONS);
    assert_eq!(defaults.tolerance_mm, DEFAULT_IK_TOLERANCE_MM);

    // Name rule.
    assert!(matches!(
        chain("", 1, &[2, 4], None).validate(),
        Err(AnimError::InvalidName { .. })
    ));
    assert!(matches!(
        chain(&"x".repeat(65), 1, &[2, 4], None).validate(),
        Err(AnimError::InvalidName { .. })
    ));
    assert!(matches!(
        chain("bad\nname", 1, &[2, 4], None).validate(),
        Err(AnimError::InvalidName { .. })
    ));

    // Zero entities.
    let mut zero_root = chain("a", 1, &[2, 4], None);
    zero_root.root = EntityId(0);
    assert!(matches!(zero_root.validate(), Err(AnimError::InvalidIk(_))));
    let mut zero_joint = chain("a", 1, &[2, 4], None);
    zero_joint.joints[0] = EntityId(0);
    assert!(matches!(
        zero_joint.validate(),
        Err(AnimError::InvalidIk(_))
    ));
    let mut zero_effector = chain("a", 1, &[2, 4], None);
    zero_effector.effector = EntityId(0);
    assert!(matches!(
        zero_effector.validate(),
        Err(AnimError::InvalidIk(_))
    ));
    let mut zero_pole = chain("a", 1, &[2, 4], None);
    zero_pole.pole = Some(EntityId(0));
    assert!(matches!(zero_pole.validate(), Err(AnimError::InvalidIk(_))));

    // Joint count and duplicates.
    let too_few = chain("a", 1, &[4], None);
    assert!(matches!(too_few.validate(), Err(AnimError::InvalidIk(_))));
    let too_many: Vec<u64> = (2..2 + MAX_IK_JOINTS_PER_CHAIN as u64 + 1).collect();
    let too_many_chain = chain("a", 1, &too_many, None);
    assert!(matches!(
        too_many_chain.validate(),
        Err(AnimError::LimitExceeded {
            what: "IK chain joints",
            ..
        })
    ));
    let duplicate = chain("a", 1, &[2, 3, 2], None);
    assert!(matches!(duplicate.validate(), Err(AnimError::InvalidIk(_))));

    // Effector must be the last joint.
    let mut mismatch = chain("a", 1, &[2, 3, 4], None);
    mismatch.effector = id(3);
    assert!(matches!(mismatch.validate(), Err(AnimError::InvalidIk(_))));

    // Pole rules.
    let pole_is_root = chain("a", 1, &[2, 4], Some(1));
    assert!(matches!(
        pole_is_root.validate(),
        Err(AnimError::InvalidIk(_))
    ));
    let pole_is_joint = chain("a", 1, &[2, 4], Some(4));
    assert!(matches!(
        pole_is_joint.validate(),
        Err(AnimError::InvalidIk(_))
    ));

    // Weight range including NaN/infinity.
    for bad_weight in [-0.001, 1.001, f32::NAN, f32::INFINITY] {
        let bad = chain("a", 1, &[2, 4], None).with_weight(bad_weight);
        assert!(
            matches!(bad.validate(), Err(AnimError::InvalidIk(_))),
            "weight {bad_weight}"
        );
    }
    assert!(chain("a", 1, &[2, 4], None)
        .with_weight(0.0)
        .validate()
        .is_ok());
    assert!(chain("a", 1, &[2, 4], None)
        .with_weight(1.0)
        .validate()
        .is_ok());

    // Iterations range.
    assert!(matches!(
        chain("a", 1, &[2, 4], None).with_iterations(0).validate(),
        Err(AnimError::InvalidIk(_))
    ));
    assert!(matches!(
        chain("a", 1, &[2, 4], None)
            .with_iterations(MAX_IK_ITERATIONS + 1)
            .validate(),
        Err(AnimError::InvalidIk(_))
    ));
    assert!(chain("a", 1, &[2, 4], None)
        .with_iterations(MIN_IK_ITERATIONS)
        .validate()
        .is_ok());
    assert!(chain("a", 1, &[2, 4], None)
        .with_iterations(MAX_IK_ITERATIONS)
        .validate()
        .is_ok());
}

#[test]
fn metadata_add_remove_and_limits() {
    let mut metadata = IkMetadata::new();
    assert!(metadata.is_empty());
    assert_eq!(metadata.len(), 0);
    assert_eq!(metadata.total_joints(), 0);
    assert!(metadata.validate().is_ok());

    metadata
        .add_chain(chain("arm", 1, &[2, 3, 4], Some(5)))
        .unwrap();
    assert_eq!(metadata.len(), 1);
    assert_eq!(metadata.total_joints(), 3);
    assert_eq!(metadata.get("arm").unwrap().root, id(1));
    assert!(metadata.get("missing").is_none());
    assert_eq!(metadata.chains().len(), 1);

    // Duplicate name is rejected without mutation.
    assert!(matches!(
        metadata.add_chain(chain("arm", 1, &[2, 4], None)),
        Err(AnimError::InvalidIk(_))
    ));
    assert_eq!(metadata.len(), 1);

    // Invalid chain is rejected without mutation.
    let bad = chain("", 1, &[2, 4], None);
    assert!(matches!(
        metadata.add_chain(bad),
        Err(AnimError::InvalidName { .. })
    ));
    assert_eq!(metadata.len(), 1);

    // Total joint limit (256) across chains of 64 joints each: 4 chains fit.
    let mut full = IkMetadata::new();
    for index in 0..MAX_IK_CHAINS {
        let base = 100 + (index as u64) * 64;
        let joints: Vec<u64> = (base..base + 64).collect();
        let result = full.add_chain(chain(&format!("c{index}"), 1, &joints, None));
        let total = (index + 1) * MAX_IK_JOINTS_PER_CHAIN;
        if total <= MAX_IK_JOINTS {
            result.unwrap();
        } else {
            assert!(
                matches!(
                    result,
                    Err(AnimError::LimitExceeded {
                        what: "IK joints",
                        ..
                    })
                ),
                "index {index}"
            );
            break;
        }
    }
    assert_eq!(full.total_joints(), MAX_IK_JOINTS);
    assert_eq!(full.len(), MAX_IK_JOINTS / MAX_IK_JOINTS_PER_CHAIN);

    // Chain count limit: 64 chains of 2 joints fit (128 total joints).
    let mut many = IkMetadata::new();
    for index in 0..MAX_IK_CHAINS {
        let base = 1000 + (index as u64) * 2;
        many.add_chain(chain(&format!("c{index}"), 1, &[base, base + 1], None))
            .unwrap();
    }
    assert_eq!(many.len(), MAX_IK_CHAINS);
    let extra = chain("overflow", 1, &[5000, 5001], None);
    assert!(matches!(
        many.add_chain(extra),
        Err(AnimError::LimitExceeded {
            what: "IK chains",
            ..
        })
    ));

    // Manual edits are caught by validate().
    let mut broken = metadata.clone();
    broken.chains.push(broken.chains[0].clone());
    assert!(matches!(broken.validate(), Err(AnimError::InvalidIk(_))));

    // Removal keeps order.
    metadata.add_chain(chain("leg", 1, &[2, 4], None)).unwrap();
    let removed = metadata.remove_chain("arm").unwrap();
    assert_eq!(removed.name, "arm");
    assert_eq!(metadata.len(), 1);
    assert_eq!(metadata.chains()[0].name, "leg");
    assert!(metadata.remove_chain("arm").is_none());
}

#[test]
fn scene_checks_distinguish_existence_and_hierarchy() {
    let scene = hierarchy_scene();
    let mut metadata = IkMetadata::new();
    metadata
        .add_chain(chain("arm", 1, &[2, 3, 4], Some(5)))
        .unwrap();
    assert!(metadata.validate_scene(&scene).is_ok());
    assert!(metadata.validate_scene_hierarchy(&scene).is_ok());

    // root may be the first joint itself.
    let mut self_root = IkMetadata::new();
    self_root
        .add_chain(chain("self", 2, &[2, 3, 4], None))
        .unwrap();
    assert!(self_root.validate_scene_hierarchy(&scene).is_ok());

    // Missing entity fails validate_scene.
    let mut missing = IkMetadata::new();
    missing
        .add_chain(chain("missing", 1, &[2, 4, 99], None))
        .unwrap();
    assert!(matches!(
        missing.validate_scene(&scene),
        Err(AnimError::InvalidIk(_))
    ));
    assert!(matches!(
        missing.validate_scene_hierarchy(&scene),
        Err(AnimError::InvalidIk(_))
    ));

    // Reversed hierarchy exists in the scene but fails only the hierarchy
    // check.
    let mut reversed = IkMetadata::new();
    reversed
        .add_chain(chain("reversed", 1, &[4, 3, 2], None))
        .unwrap();
    assert!(reversed.validate_scene(&scene).is_ok());
    assert!(matches!(
        reversed.validate_scene_hierarchy(&scene),
        Err(AnimError::InvalidIk(_))
    ));

    // Root must be an ancestor of the first joint.
    let mut wrong_root = IkMetadata::new();
    wrong_root
        .add_chain(chain("wrong-root", 5, &[2, 3, 4], None))
        .unwrap();
    assert!(wrong_root.validate_scene(&scene).is_ok());
    assert!(matches!(
        wrong_root.validate_scene_hierarchy(&scene),
        Err(AnimError::InvalidIk(_))
    ));

    // Intermediate unlisted entities are allowed.
    let mut with_gap = IkMetadata::new();
    with_gap.add_chain(chain("gap", 1, &[2, 4], None)).unwrap();
    assert!(with_gap.validate_scene_hierarchy(&scene).is_ok());

    // Invalid metadata is reported before scene lookups.
    let mut invalid = IkMetadata::new();
    invalid.chains.push(chain("", 1, &[2, 4], None));
    assert!(matches!(
        invalid.validate_scene(&scene),
        Err(AnimError::InvalidName { .. })
    ));
}

#[test]
fn text_roundtrip_order_and_malformed_documents() {
    let mut metadata = IkMetadata::new();
    metadata
        .add_chain(
            chain("arm \"left\" ✨", 1, &[2, 3, 4], Some(5))
                .with_weight(0.5)
                .with_iterations(32)
                .with_tolerance_mm(7),
        )
        .unwrap();
    metadata
        .add_chain(chain("leg", 10, &[11, 12], None).with_weight(0.0))
        .unwrap();
    let text = metadata.to_text();
    assert!(text.starts_with(&format!("{IK_HEADER}\n")));
    assert!(text.contains("chain \"arm \\\"left\\\" ✨\"\n"));
    assert!(text.contains("pole 5\n"));
    assert!(text.contains("pole none\n"));
    assert!(text.contains("weight 0.5\n"));
    assert!(text.contains("weight 0\n"));
    assert!(text.ends_with("end\n"));
    assert_eq!(metadata.try_to_text().unwrap(), text);

    let parsed = IkMetadata::from_text(&text).unwrap();
    assert_eq!(parsed, metadata);
    assert_eq!(parsed.to_text(), text);
    // Parsing is stable when the final newline is omitted.
    assert_eq!(
        IkMetadata::from_text(text.strip_suffix('\n').unwrap()).unwrap(),
        metadata
    );

    // Empty metadata round-trips.
    let empty = IkMetadata::new();
    assert_eq!(empty.to_text(), format!("{IK_HEADER}\n"));
    assert_eq!(IkMetadata::from_text(&empty.to_text()).unwrap(), empty);

    let good = metadata.to_text();
    let bad_documents: Vec<String> = vec![
        String::new(),
        "trit-anim-ik 2\n".to_owned(),
        // Missing field.
        format!("{IK_HEADER}\nchain \"x\"\nroot 1\nend\n"),
        // Reordered fields (effector before root).
        format!(
            "{IK_HEADER}\nchain \"x\"\neffector 2\nroot 1\npole none\nweight 1\niterations 16\ntolerance_mm 1\njoints 2 3\nend\n"
        ),
        // Non-canonical float.
        good.replacen("weight 0.5", "weight 0.50", 1),
        // Unknown field.
        good.replacen("root 1\n", "root 1\nbogus 2\n", 1),
        // Duplicate chain name.
        format!("{good}chain \"arm \\\"left\\\" ✨\"\nroot 1\neffector 4\npole 5\nweight 1\niterations 16\ntolerance_mm 1\njoints 2 3 4\nend\n"),
        // Effector mismatch.
        good.replacen("effector 4\n", "effector 3\n", 1),
        // Zero root.
        good.replacen("root 1\n", "root 0\n", 1),
        // Missing trailing end.
        format!("{IK_HEADER}\nchain \"x\"\nroot 1\neffector 2\npole none\nweight 1\niterations 16\ntolerance_mm 1\njoints 2 3\n"),
        // Trailing data.
        format!("{good}extra\n"),
        // Iteration bounds.
        good.replacen("iterations 32", "iterations 0", 1),
        good.replacen("iterations 32", "iterations 65", 1),
        // Weight outside range.
        good.replacen("weight 0.5", "weight 1.5", 1),
        // Duplicate joint.
        good.replacen("joints 2 3 4", "joints 2 2 4", 1),
        // Too few joints.
        good.replacen("joints 2 3 4", "joints 4", 1),
        // Pole equals joint.
        good.replacen("pole 5", "pole 3", 1),
    ];
    for document in bad_documents {
        let error = IkMetadata::from_text(&document)
            .expect_err(&format!("document must be rejected:\n{document}"));
        assert!(
            matches!(error, AnimError::Parse { .. }),
            "unexpected error {error:?} for:\n{document}"
        );
        assert!(!error.to_string().is_empty());
    }
}
