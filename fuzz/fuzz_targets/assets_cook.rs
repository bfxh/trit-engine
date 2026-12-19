#![no_main]

use libfuzzer_sys::fuzz_target;
use trit_assets::{builtin_registry, ProjectConfig};
use trit_cook::{CookBundle, CookManifest, ImportInput, ImporterId};
use trit_scene::ComponentRegistry;

fuzz_target!(|data: &[u8]| {
    const MAX_TEXT: usize = 512 * 1024;
    if data.len() > MAX_TEXT {
        return;
    }
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    if let Ok(project) = ProjectConfig::from_text(text) {
        let canonical = project.to_text();
        let again = ProjectConfig::from_text(&canonical).expect("canonical project must reparse");
        assert_eq!(again, project);
    }
    if let Ok(manifest) = CookManifest::from_text(text) {
        let canonical = manifest.to_text();
        let again =
            CookManifest::from_text(&canonical).expect("canonical manifest must reparse");
        assert_eq!(again, manifest);
    }
    if let Ok(bundle) = CookBundle::from_text(text) {
        let canonical = bundle.to_text();
        let again = CookBundle::from_text(&canonical).expect("canonical bundle must reparse");
        assert_eq!(again, bundle);
    }
    if let Ok(registry) = ComponentRegistry::from_text(text) {
        let canonical = registry.to_text();
        let again =
            ComponentRegistry::from_text(&canonical).expect("canonical schema must reparse");
        assert_eq!(again, registry);
    }

    // Built-in importers run over arbitrary source bytes without panicking;
    // an accepted import must pass the cook pipeline's output validation.
    let registry = builtin_registry();
    let settings = std::collections::BTreeMap::new();
    let guid = trit_cook::AssetGuid::from_bytes([0x5a; 16]);
    for (importer_name, path) in [
        ("text", "data/input.txt"),
        ("json", "data/input.json"),
        ("level", "levels/input.scene"),
        ("anim-clip", "anim/input.anim"),
        ("material-manifest", "materials/input.manifest"),
    ] {
        let Some(importer) = registry.get(importer_name) else {
            continue;
        };
        let input = ImportInput {
            guid,
            path,
            settings: &settings,
            source: data,
        };
        if let Ok(output) = importer.import(&input) {
            let id = ImporterId::new(importer_name).expect("builtin importer id");
            assert!(
                trit_cook::validate_import_output(guid, &id, &output).is_ok(),
                "accepted import from {importer_name} must be a valid cook output"
            );
        }
    }
});
