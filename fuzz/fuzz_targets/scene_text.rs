#![no_main]

use libfuzzer_sys::fuzz_target;
use trit_scene::{Prefab, PrefabLibrary, Scene};

fuzz_target!(|data: &[u8]| {
    const MAX_TEXT: usize = 512 * 1024;
    if data.len() > MAX_TEXT {
        return;
    }
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    if let Ok(scene) = Scene::from_text(text) {
        let canonical = scene.to_text();
        let reparsed = Scene::from_text(&canonical).expect("canonical scene text must reparse");
        assert_eq!(reparsed.to_text(), canonical);
        assert_eq!(reparsed.len(), scene.len());
        assert_eq!(reparsed.next_id(), scene.next_id());
    }
    if let Ok(prefab) = Prefab::from_text(text) {
        let canonical = prefab.to_text();
        let reparsed = Prefab::from_text(&canonical).expect("canonical prefab text must reparse");
        assert_eq!(reparsed, prefab);
    }
    if let Ok(library) = PrefabLibrary::from_text(text) {
        let canonical = library.to_text();
        let reparsed =
            PrefabLibrary::from_text(&canonical).expect("canonical prefab library must reparse");
        assert_eq!(reparsed, library);
    }
});
