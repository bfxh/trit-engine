//! Importer contract, importer registry and artifact output validation.
//!
//! Importers must be deterministic: the cook pipeline derives cache keys from
//! the importer name, version, settings, source bytes and dependency cache
//! keys, and trusts that the same inputs produce the same artifacts. Bump
//! [`Importer::version`] whenever the output of an importer changes.

use std::collections::{BTreeMap, BTreeSet};

use crate::error::{CookError, ImportOutputViolation};
use crate::guid::{is_valid_token, AssetGuid, ImporterId};

/// Maximum number of artifacts one import may return.
pub const MAX_ARTIFACTS_PER_ASSET: usize = 256;

/// Maximum size in bytes of one artifact.
pub const MAX_ARTIFACT_BYTES: usize = 64 * 1024 * 1024;

/// Maximum total size in bytes of all artifacts of one import.
pub const MAX_ARTIFACT_TOTAL_BYTES: u64 = 256 * 1024 * 1024;

/// Input handed to an importer for one asset.
#[derive(Clone, Copy, Debug)]
pub struct ImportInput<'a> {
    /// Asset being cooked.
    pub guid: AssetGuid,
    /// Validated relative source path of the asset.
    pub path: &'a str,
    /// Settings entry map for the asset (sorted by key).
    pub settings: &'a BTreeMap<String, String>,
    /// Source file bytes.
    pub source: &'a [u8],
}

/// One artifact produced by an importer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Artifact {
    /// Label, unique within one import: 1..=64 bytes of `[a-z0-9_.-]`.
    pub label: String,
    /// Artifact content.
    pub bytes: Vec<u8>,
}

/// Artifacts returned by [`Importer::import`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImportOutput {
    /// Produced artifacts. Order does not matter; the pipeline stores them
    /// sorted by label.
    pub artifacts: Vec<Artifact>,
}

/// A deterministic source-to-artifact converter.
pub trait Importer {
    /// Unique importer name, validated like an [`ImporterId`] on registration.
    fn name(&self) -> &str;

    /// Version of the importer's behavior. Include this in the value returned
    /// by [`Importer::version`] for cache invalidation.
    fn version(&self) -> u32;

    /// Converts one asset source into artifacts.
    ///
    /// Any error is propagated by the cook pipeline as
    /// [`CookError::Importer`]. Output violating the artifact contract is
    /// reported as [`CookError::InvalidImporterOutput`].
    fn import(&self, input: &ImportInput<'_>) -> Result<ImportOutput, CookError>;
}

/// A set of importers keyed by their validated name.
#[derive(Default)]
pub struct ImporterRegistry {
    importers: BTreeMap<ImporterId, Box<dyn Importer>>,
}

impl ImporterRegistry {
    /// Creates an empty registry.
    pub fn new() -> Self {
        Self {
            importers: BTreeMap::new(),
        }
    }

    /// Registers an importer under its [`Importer::name`].
    ///
    /// The name must be a valid [`ImporterId`] and must not already be taken.
    pub fn register(&mut self, importer: Box<dyn Importer>) -> Result<(), CookError> {
        let id = ImporterId::new(importer.name())?;
        if self.importers.contains_key(&id) {
            return Err(CookError::DuplicateImporter {
                name: id.as_str().to_string(),
            });
        }
        self.importers.insert(id, importer);
        Ok(())
    }

    /// Looks up an importer by name.
    pub fn get(&self, name: &str) -> Option<&dyn Importer> {
        self.importers.get(name).map(|importer| importer.as_ref())
    }

    /// Removes an importer by name and returns whether it was present.
    pub fn remove(&mut self, name: &str) -> bool {
        self.importers.remove(name).is_some()
    }

    /// Returns the number of registered importers.
    pub fn len(&self) -> usize {
        self.importers.len()
    }

    /// Returns whether the registry is empty.
    pub fn is_empty(&self) -> bool {
        self.importers.is_empty()
    }

    /// Returns all registered names in ascending order.
    pub fn names(&self) -> Vec<&str> {
        self.importers.keys().map(ImporterId::as_str).collect()
    }
}

/// Validates an importer's output against the artifact contract.
///
/// Checks, in order: at most [`MAX_ARTIFACTS_PER_ASSET`] artifacts, every
/// label valid ([`ImportOutputViolation::InvalidLabel`]) and unique
/// ([`ImportOutputViolation::DuplicateLabel`]), each artifact at most
/// [`MAX_ARTIFACT_BYTES`] bytes and the running total at most
/// [`MAX_ARTIFACT_TOTAL_BYTES`] bytes. Violations are returned as
/// [`CookError::InvalidImporterOutput`].
pub fn validate_import_output(
    asset: AssetGuid,
    importer: &ImporterId,
    output: &ImportOutput,
) -> Result<(), CookError> {
    validate_output_with_limits(
        asset,
        importer,
        output,
        MAX_ARTIFACTS_PER_ASSET,
        MAX_ARTIFACT_BYTES,
        MAX_ARTIFACT_TOTAL_BYTES,
    )
}

pub(crate) fn validate_output_with_limits(
    asset: AssetGuid,
    importer: &ImporterId,
    output: &ImportOutput,
    max_artifacts: usize,
    max_artifact_bytes: usize,
    max_total_bytes: u64,
) -> Result<(), CookError> {
    let invalid = |violation: ImportOutputViolation| CookError::InvalidImporterOutput {
        asset,
        importer: importer.clone(),
        violation,
    };
    if output.artifacts.len() > max_artifacts {
        return Err(invalid(ImportOutputViolation::TooManyArtifacts {
            count: output.artifacts.len(),
            limit: max_artifacts,
        }));
    }
    let mut labels: BTreeSet<&str> = BTreeSet::new();
    let mut total: u64 = 0;
    for artifact in &output.artifacts {
        if !is_valid_token(&artifact.label) {
            return Err(invalid(ImportOutputViolation::InvalidLabel {
                label: artifact.label.clone(),
            }));
        }
        if !labels.insert(artifact.label.as_str()) {
            return Err(invalid(ImportOutputViolation::DuplicateLabel {
                label: artifact.label.clone(),
            }));
        }
        let size = artifact.bytes.len();
        if size > max_artifact_bytes {
            return Err(invalid(ImportOutputViolation::ArtifactTooLarge {
                label: artifact.label.clone(),
                bytes: size,
                limit: max_artifact_bytes,
            }));
        }
        total = total.saturating_add(size as u64);
        if total > max_total_bytes {
            return Err(invalid(ImportOutputViolation::TotalTooLarge {
                bytes: total,
                limit: max_total_bytes,
            }));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asset() -> AssetGuid {
        AssetGuid::from_bytes([7; 16])
    }

    fn artifact(label: &str, size: usize) -> Artifact {
        Artifact {
            label: label.to_string(),
            bytes: vec![0; size],
        }
    }

    fn output(artifacts: Vec<Artifact>) -> ImportOutput {
        ImportOutput { artifacts }
    }

    fn check(
        output: &ImportOutput,
        max_artifacts: usize,
        max_artifact_bytes: usize,
        max_total_bytes: u64,
    ) -> Result<(), CookError> {
        validate_output_with_limits(
            asset(),
            &ImporterId::new("imp").expect("id"),
            output,
            max_artifacts,
            max_artifact_bytes,
            max_total_bytes,
        )
    }

    #[test]
    fn limits_accept_boundary_and_reject_excess() {
        let ok = output(vec![artifact("a", 4), artifact("b", 4)]);
        assert!(check(&ok, 2, 4, 8).is_ok());

        let too_many = output(vec![artifact("a", 1), artifact("b", 1), artifact("c", 1)]);
        assert!(matches!(
            check(&too_many, 2, 4, 8),
            Err(CookError::InvalidImporterOutput {
                violation: ImportOutputViolation::TooManyArtifacts { count: 3, limit: 2 },
                ..
            })
        ));

        let too_large = output(vec![artifact("a", 5)]);
        assert!(matches!(
            check(&too_large, 2, 4, 8),
            Err(CookError::InvalidImporterOutput {
                violation: ImportOutputViolation::ArtifactTooLarge {
                    bytes: 5,
                    limit: 4,
                    ..
                },
                ..
            })
        ));

        let total_too_large = output(vec![artifact("a", 4), artifact("b", 5)]);
        assert!(matches!(
            check(&total_too_large, 2, 8, 8),
            Err(CookError::InvalidImporterOutput {
                violation: ImportOutputViolation::TotalTooLarge { bytes: 9, limit: 8 },
                ..
            })
        ));

        let bad_label = output(vec![artifact("Bad Label", 1)]);
        assert!(matches!(
            check(&bad_label, 2, 4, 8),
            Err(CookError::InvalidImporterOutput {
                violation: ImportOutputViolation::InvalidLabel { .. },
                ..
            })
        ));

        let duplicate = output(vec![artifact("a", 1), artifact("a", 2)]);
        assert!(matches!(
            check(&duplicate, 2, 4, 8),
            Err(CookError::InvalidImporterOutput {
                violation: ImportOutputViolation::DuplicateLabel { .. },
                ..
            })
        ));

        assert!(check(&ImportOutput::default(), 0, 0, 0).is_ok());
    }
}
