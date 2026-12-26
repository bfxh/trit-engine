//! Applying and running a parsed script.
//!
//! Split out of `script.rs` in round 107; same code, own module.

use super::*;

/// Applies every operation of `script` to `doc` in order.
///
/// Each edit command goes through [`SceneDocument::apply`] (so schema
/// enforcement, history, transactions and selection reconciliation apply) and
/// `begin`/`commit`/`rollback` call the matching document transaction methods.
/// `instantiate-library` commands resolve their prefab in `library`; a missing
/// library or unknown prefab fails.
///
/// The script is atomic: if any operation fails, the document is restored from
/// a clone taken before the script started, so scene text and events, saved
/// baseline and dirty flag, undo/redo stacks, transaction state, selection,
/// registry and schema policy are exactly as before the call. On success the
/// document keeps every change (including an open transaction when the script
/// leaves one open) and the [`ScriptReport`] is returned.
pub fn apply_script(
    doc: &mut SceneDocument,
    script: &SceneScript,
    library: Option<&PrefabLibrary>,
) -> Result<ScriptReport, ScriptError> {
    let backup = doc.clone();
    match run_script(doc, script, library) {
        Ok(report) => Ok(report),
        Err(error) => {
            *doc = backup;
            Err(error)
        }
    }
}

pub(super) fn run_script(
    doc: &mut SceneDocument,
    script: &SceneScript,
    library: Option<&PrefabLibrary>,
) -> Result<ScriptReport, ScriptError> {
    let mut report = ScriptReport {
        applied: 0,
        created_entities: Vec::new(),
        transactions_committed: 0,
        transactions_rolled_back: 0,
    };
    for op in script.ops() {
        match op {
            ScriptOp::Begin { label, .. } => {
                doc.begin_transaction(label.clone())
                    .map_err(ScriptError::Document)?;
            }
            ScriptOp::Commit { .. } => {
                if doc
                    .commit_transaction()
                    .map_err(ScriptError::Document)?
                    .is_some()
                {
                    report.transactions_committed += 1;
                }
            }
            ScriptOp::Rollback { .. } => {
                doc.rollback_transaction().map_err(ScriptError::Document)?;
                report.transactions_rolled_back += 1;
            }
            ScriptOp::Command { command, .. } => {
                let edit = command.to_edit_command(library)?;
                let outcome = doc.apply(edit).map_err(ScriptError::Document)?;
                report.applied += 1;
                match outcome.outcome {
                    SceneCommandOutcome::Entity(id) => report.created_entities.push(id),
                    SceneCommandOutcome::Instantiated { entities, .. }
                    | SceneCommandOutcome::Composed { entities, .. } => {
                        report.created_entities.extend(entities);
                    }
                    SceneCommandOutcome::Prefab(_) | SceneCommandOutcome::Applied => {}
                }
            }
        }
    }
    Ok(report)
}
