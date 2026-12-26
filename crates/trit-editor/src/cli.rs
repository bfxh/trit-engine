//! Headless command line interface for the editor crate.
//!
//! [`run`] takes the arguments after the program name and returns a
//! [`CliOutcome`] (exit code plus standard output) or a [`CliError`] (usage or
//! operation error). The binary in `src/bin/trit-editor.rs` prints the outcome
//! or error and exits with the matching code.
//!
//! # Subcommands
//!
//! - `validate <file>... [--kind auto|scene|prefab|world] [--schema <file>
//!   [--schema-policy allow-unknown|strict]]` — strict validation of scene,
//!   prefab and world files; reports every bad file and continues. With
//!   `--schema` every scene file is also validated against a
//!   `trit-component-schema 1` registry; non-scene files are reported invalid.
//! - `convert (--out-dir <dir> | --out <file>) <file>... [--kind ...]
//!   [--schema <file> [--schema-policy ...]]` — canonicalize files
//!   (`Scene::try_to_text` / `Prefab::try_to_text` / `World::to_scene_text`)
//!   into an output directory (same file name) or a single output file;
//!   refuses to overwrite an input, writes atomically. With `--schema` scene
//!   inputs are validated before the canonical text (which contains the same
//!   components) is written; non-scene inputs fail.
//! - `diff <old> <new> [--patch-out <file>]` — structural diff summary of two
//!   scene files; `--patch-out` additionally writes the `trit-scene-diff 1`
//!   patch turning `old` into `new`.
//! - `merge --base <file> --ours <file> --theirs <file> --out <file>
//!   [--prefer ours|theirs] [--patch-out <file>]
//!   [--schema <file> [--schema-policy ...]]` — three-way merge of scene files;
//!   unresolved conflicts print `conflict entity=<id> ...` lines, write nothing
//!   and exit 1. With `--schema` inputs are validated before merging and the
//!   merged scene is validated before anything is written. `--patch-out`
//!   writes the `trit-scene-diff 1` patch from `ours` to the merged scene.
//! - `refs <file>... [--component <name>]... [--asset <value>]
//!   [--cook-manifest <manifest> --cache <dir>] [--guid <guid>]` — list asset
//!   references in scene files; with a cooked manifest + cache each reference
//!   is resolved to its cooked asset (GUID + artifacts) or marked `unresolved`
//!   (exit code 1 when any matched reference is unresolved); `--guid` lists
//!   references that resolve to a cooked GUID.
//! - `prefab list --library <file>` / `prefab validate --library <file>` /
//!   `prefab instantiate --library <file> --scene <file> --prefab <name>
//!   --out <file> [--parent <id>]` — inspect, validate and instantiate from a
//!   `trit-prefab-lib 1` prefab library.
//! - `apply-script --scene <file> --script <file> --out <file>
//!   [--library <file>] [--schema <file> [--schema-policy ...]]` — replay a
//!   `trit-editor-script 1` command script against a scene document and write
//!   the resulting scene atomically.
//! - `help`, `--help`, `-h` — print usage.
//!
//! Every flag accepts both `--flag value` and `--flag=value`. Unknown options,
//! missing values and repeated single-valued options are usage errors (exit
//! code 2). Operation errors (unreadable or malformed input for `diff`, `merge`,
//! `refs`, `prefab` and `apply-script`, a bad `--schema` file, or failed
//! writes) are reported through [`CliError::Operation`] (exit code 1).
//! `validate` and `convert` never stop at a bad input file: they report it on
//! standard output, keep going and finish with exit code 1.

use std::fmt;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use trit_scene::{
    ComponentRegistry, ComponentValue, EntityId, Prefab, PrefabLibrary, Scene, PREFAB_HEADER,
    SCENE_HEADER,
};
use trit_world::World;

use crate::merge::{
    diff_scenes, encode_component_value, merge_scenes_via_patch, scene_patch, MergeConflictKind,
    MergePreference,
};
use crate::refs::{
    canonical_guid_text, scan_scene_asset_refs, AssetRefRules, AssetRefTarget, AssetRefValue,
    CookedAssetLookup, CookedAssetResolution, SceneAssetRef,
};
use crate::replace_file_atomically;
use crate::scene_command::SceneEditCommand;
use crate::scene_document::{SceneDocument, SchemaPolicy};
use crate::script::{apply_script, SceneScript};

mod args;
mod convert;
mod merge;
mod prefab;
mod script_cmd;

use self::args::*;
pub use self::args::{run, CliError, CliOutcome};
use self::convert::*;
use self::merge::*;
use self::prefab::*;
use self::script_cmd::*;

/// Usage text printed by `help`, `--help` and `-h`.
const HELP: &str = "\
trit-editor - headless scene tools

USAGE:
    trit-editor <command> [options]

COMMANDS:
    validate <file>... [--kind auto|scene|prefab|world]
             [--schema <file> [--schema-policy allow-unknown|strict]]
        Strictly validate scene, prefab and world files. --kind auto (default)
        detects the format from the first line: `trit-scene 1`, `trit-prefab 1`
        or a `trit-world` version header (1..=10). Prints
        `validate: ok files=<n> entities=<n>` and exits 0 when every file is
        valid. Bad files are reported as `invalid <file>: <error>` (validation
        continues with the remaining files), followed by
        `validate: failed files=<n> invalid=<m>` and exit code 1. `entities`
        counts scene entities, prefab entities (including the root) and world
        bodies plus statics. With --schema every scene file is also validated
        against the `trit-component-schema 1` registry (non-scene files are
        invalid); --schema-policy defaults to allow-unknown, `strict` rejects
        components without a schema.

    convert (--out-dir <dir> | --out <file>) <file>... [--kind auto|scene|prefab|world]
            [--schema <file> [--schema-policy allow-unknown|strict]]
        Parse each input and write its canonical text (scene and prefab
        `try_to_text`, world `to_scene_text`) atomically. --out-dir writes
        <dir>/<input file name> for every input (creating <dir> if needed);
        --out writes one explicit file and accepts exactly one input. An output
        path that resolves to its input path is refused. With --schema scene
        inputs are validated before writing (non-scene inputs fail). Prints
        `converted <in> -> <out>` per file; failed inputs are reported as
        `failed <in>: <error>` without writing anything, remaining files are
        still processed, and the summary is
        `convert: ok files=<n>` (exit 0) or
        `convert: failed files=<n> converted=<ok> failed=<bad>` (exit 1).

    diff <old> <new> [--patch-out <file>]
        Compare two scene files structurally and print
        `diff: entities_added=<n> entities_removed=<n> components_added=<n> components_modified=<n> components_removed=<n> parent_changes=<n>`
        followed by `diff: identical` when nothing changed. Exits 0.
        --patch-out writes the `trit-scene-diff 1` patch turning old into new
        atomically (creating parent directories) and prints
        `diff: patch written=<file>`; the patch path must differ from both
        inputs.

    merge --base <file> --ours <file> --theirs <file> --out <file>
          [--prefer ours|theirs] [--patch-out <file>]
          [--schema <file> [--schema-policy allow-unknown|strict]]
        Three-way merge of three scene files. Without --prefer, any conflict
        prints one `conflict entity=<id> ...` line per conflict plus
        `merge: unresolved conflicts=<n>`, writes nothing and exits 1. With
        --prefer (or when there are no conflicts) the merged scene is written
        atomically to --out (creating parent directories) and
        `merge: ok conflicts=<n> ours=<n> theirs=<n>` is printed (exit 0).
        --out must differ from every input path; inputs are never modified.
        With --schema the inputs are validated before merging and the merged
        scene is validated before writing. --patch-out writes the
        `trit-scene-diff 1` patch from ours to the merged scene and prints
        `merge: patch written=<file>`; it is not written while conflicts are
        unresolved and must differ from every input and from --out.

    refs <file>... [--component <name>]... [--asset <value>]
         [--cook-manifest <manifest> --cache <dir>] [--guid <guid>]
        Scan scene files for asset references and print
        `<file>:<entity>:<component>=<value>` lines sorted by file, entity id
        and component name, followed by `refs: matches=<n>`. Without
        --component the default rules apply (render.asset, asset, texture,
        model); each --component replaces the default set with the listed
        names. --asset keeps only references matching the value: a decimal u64
        matches numeric references, anything else matches text exactly.
        Zero matches still print `refs: matches=0` and exit 0.
        With --cook-manifest and --cache (both required together) every matched
        reference is resolved through the verified runtime asset library:
        resolved lines append `guid=<guid> artifacts=<label>:<hash>:<bytes>,...`
        (or `artifacts=none`), unresolved lines append `unresolved`, and the
        summary becomes `refs: matches=<n> resolved=<r> unresolved=<u>` with
        exit code 1 when any matched reference is unresolved. --guid requires
        the manifest and cache, cannot be combined with --asset, and lists only
        references that resolve to that GUID (numeric ids mapped to the GUID
        plus matching GUID text); it exits 0.

    prefab list --library <file>
        Load a `trit-prefab-lib 1` library strictly and print one
        `prefab <name> entities=<n>` line per prefab in ascending name order,
        followed by `prefab: list count=<n>`. Exits 0.

    prefab validate --library <file>
        Load a prefab library strictly, round-trip every prefab through its
        canonical prefab text and instantiate it into a fresh scene. Prints
        `prefab: ok prefabs=<n> entities=<n>` and exits 0; a bad library is an
        operation error (exit 1).

    prefab instantiate --library <file> --scene <file> --prefab <name> --out <file> [--parent <id>]
        Instantiate library prefab <name> into the scene and write the result
        atomically to --out (creating parent directories). --parent names an
        optional existing non-zero entity id in the scene. --out must differ
        from --scene and --library. Prints
        `prefab: ok prefab=<name> root=<id> entities=<n> out=<file>`. A missing
        prefab, missing parent or invalid scene writes nothing and is an
        operation error (exit 1); an invalid --parent value is a usage error.

    apply-script --scene <file> --script <file> --out <file>
                 [--library <file>] [--schema <file>]
                 [--schema-policy allow-unknown|strict]
        Replay a `trit-editor-script 1` command script against the scene and
        write the resulting scene atomically to --out (creating parent
        directories). --library supplies the prefab library used by
        `instantiate-library`; --schema attaches a component registry that
        validates the initial scene and every command. --out must differ from
        every input path (scene, script, library, schema). A rejected script
        restores the document and writes nothing (an existing --out file is
        left untouched). Prints `apply-script: ok applied=<n> entities=<n>`.

    help, --help, -h
        Show this help.

OPTIONS:
    --flag value and --flag=value are both accepted.
    Exit codes: 0 success, 1 invalid files / unresolved conflicts / operation
    failure, 2 usage error.
";
