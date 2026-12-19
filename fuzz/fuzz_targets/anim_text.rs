#![no_main]

use libfuzzer_sys::fuzz_target;
use trit_anim::{AnimationClip, AnimationGraph, AnimationStateMachine, IkMetadata};

fuzz_target!(|data: &[u8]| {
    const MAX_TEXT: usize = 512 * 1024;
    if data.len() > MAX_TEXT {
        return;
    }
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    if let Ok(clip) = AnimationClip::from_text(text) {
        let canonical = clip.to_text();
        let reparsed =
            AnimationClip::from_text(&canonical).expect("canonical clip text must reparse");
        assert_eq!(reparsed, clip);
    }
    if let Ok(machine) = AnimationStateMachine::from_text(text) {
        let canonical = machine.to_text();
        let reparsed = AnimationStateMachine::from_text(&canonical)
            .expect("canonical state machine text must reparse");
        assert_eq!(reparsed, machine);
        assert_eq!(reparsed.to_text(), canonical);
    }
    if let Ok(graph) = AnimationGraph::from_text(text) {
        let canonical = graph.to_text();
        let reparsed =
            AnimationGraph::from_text(&canonical).expect("canonical graph text must reparse");
        assert_eq!(reparsed, graph);
        assert_eq!(reparsed.to_text(), canonical);
        assert!(reparsed.instantiate().is_ok());
    }
    if let Ok(metadata) = IkMetadata::from_text(text) {
        let canonical = metadata.to_text();
        let reparsed =
            IkMetadata::from_text(&canonical).expect("canonical IK metadata must reparse");
        assert_eq!(reparsed, metadata);
    }
});
