mod common;

use common::{call_count, counter, guid, importer_id, TestImporter};
use trit_cook::{
    validate_import_output, Artifact, CookError, ImportInput, ImportOutput, ImporterRegistry,
    MAX_ARTIFACTS_PER_ASSET,
};

#[test]
fn registry_register_lookup_remove_and_names() {
    let mut registry = ImporterRegistry::new();
    assert!(registry.is_empty());
    assert_eq!(registry.len(), 0);
    assert!(registry.names().is_empty());
    assert!(registry.get("echo").is_none());

    let zeta_calls = counter();
    let alpha_calls = counter();
    registry
        .register(Box::new(TestImporter::echo("zeta", 2, &zeta_calls)))
        .unwrap();
    registry
        .register(Box::new(TestImporter::echo("alpha", 1, &alpha_calls)))
        .unwrap();
    assert_eq!(registry.len(), 2);
    assert!(!registry.is_empty());
    assert_eq!(registry.names(), vec!["alpha", "zeta"]);
    assert_eq!(registry.get("zeta").unwrap().name(), "zeta");
    assert_eq!(registry.get("zeta").unwrap().version(), 2);
    assert_eq!(registry.get("alpha").unwrap().version(), 1);
    assert!(registry.get("missing").is_none());

    // Calling through the registry reaches the registered importer.
    let duplicate = registry
        .register(Box::new(TestImporter::echo("alpha", 9, &counter())))
        .unwrap_err();
    assert_eq!(
        duplicate,
        CookError::DuplicateImporter {
            name: "alpha".to_string()
        }
    );
    assert_eq!(registry.len(), 2);

    for bad in ["", "Bad Name", "Upper", "a/b", &"x".repeat(65)] {
        let err = registry
            .register(Box::new(TestImporter::echo(bad, 1, &counter())))
            .unwrap_err();
        assert!(
            matches!(err, CookError::InvalidImporterId { .. }),
            "expected InvalidImporterId for {bad:?}, got {err:?}"
        );
    }
    assert_eq!(registry.len(), 2);

    let settings = std::collections::BTreeMap::new();
    let input = ImportInput {
        guid: guid(1),
        path: "a.txt",
        settings: &settings,
        source: b"body",
    };
    let output = registry.get("zeta").unwrap().import(&input).unwrap();
    assert_eq!(call_count(&zeta_calls), 1);
    assert_eq!(call_count(&alpha_calls), 0);
    assert_eq!(output.artifacts[0].label, "main");
    assert_eq!(output.artifacts[0].bytes, b"body");

    assert!(registry.remove("alpha"));
    assert!(!registry.remove("alpha"));
    assert_eq!(registry.names(), vec!["zeta"]);
    assert!(registry.get("alpha").is_none());
    assert!(registry.remove("zeta"));
    assert!(registry.is_empty());
}

fn check(output: &ImportOutput) -> Result<(), CookError> {
    validate_import_output(guid(1), &importer_id("imp"), output)
}

#[test]
fn validate_output_checks_labels_and_duplicates() {
    assert!(check(&ImportOutput::default()).is_ok());
    let good = ImportOutput {
        artifacts: vec![
            Artifact {
                label: "a".to_string(),
                bytes: vec![1],
            },
            Artifact {
                label: "b.c-d_e".to_string(),
                bytes: vec![2, 3],
            },
            Artifact {
                label: "0".to_string(),
                bytes: Vec::new(),
            },
        ],
    };
    assert!(check(&good).is_ok());

    for bad_label in ["", "Upper", "has space", "bad/slash", &"l".repeat(65)] {
        let output = ImportOutput {
            artifacts: vec![Artifact {
                label: bad_label.to_string(),
                bytes: Vec::new(),
            }],
        };
        match check(&output) {
            Err(CookError::InvalidImporterOutput {
                asset,
                importer,
                violation,
            }) => {
                assert_eq!(asset, guid(1));
                assert_eq!(importer, importer_id("imp"));
                assert_eq!(
                    violation,
                    trit_cook::ImportOutputViolation::InvalidLabel {
                        label: bad_label.to_string()
                    }
                );
            }
            other => panic!("unexpected result for {bad_label:?}: {other:?}"),
        }
    }

    let duplicate = ImportOutput {
        artifacts: vec![
            Artifact {
                label: "same".to_string(),
                bytes: vec![1],
            },
            Artifact {
                label: "other".to_string(),
                bytes: vec![2],
            },
            Artifact {
                label: "same".to_string(),
                bytes: vec![3],
            },
        ],
    };
    assert_eq!(
        check(&duplicate),
        Err(CookError::InvalidImporterOutput {
            asset: guid(1),
            importer: importer_id("imp"),
            violation: trit_cook::ImportOutputViolation::DuplicateLabel {
                label: "same".to_string()
            },
        })
    );
}

#[test]
fn validate_output_enforces_artifact_count_limit() {
    let full = ImportOutput {
        artifacts: (0..MAX_ARTIFACTS_PER_ASSET)
            .map(|index| Artifact {
                label: format!("a{index}"),
                bytes: Vec::new(),
            })
            .collect(),
    };
    assert_eq!(full.artifacts.len(), 256);
    assert!(check(&full).is_ok());

    let mut too_many = full;
    too_many.artifacts.push(Artifact {
        label: "overflow".to_string(),
        bytes: Vec::new(),
    });
    assert_eq!(
        check(&too_many),
        Err(CookError::InvalidImporterOutput {
            asset: guid(1),
            importer: importer_id("imp"),
            violation: trit_cook::ImportOutputViolation::TooManyArtifacts {
                count: 257,
                limit: MAX_ARTIFACTS_PER_ASSET,
            },
        })
    );
}
