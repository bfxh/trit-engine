//! Import / export signature validation helpers.
//!
//! Split out of `scene.rs` in round 107; same code, own module.

use super::*;

pub(super) fn func_matches(ty: &FuncType, params: &[ValType]) -> bool {
    ty.params() == params && ty.results().is_empty()
}

/// Static check of every import: only the twelve `trit` scene functions with exact
/// signatures. Returns `true` when any imported function carries a byte range (and
/// therefore requires an exported `memory`).
pub(super) fn validate_imports(module: &Module) -> Result<bool, WasmError> {
    let mut uses_memory = false;
    for import in module.imports() {
        let module_name = import.module();
        let field = import.name();
        if module_name != HOST_MODULE {
            return Err(WasmError::ForbiddenImport {
                module: bounded(module_name, MAX_NAME_BYTES),
                name: bounded(field, MAX_NAME_BYTES),
                reason: "only imports from module `trit` are allowed".to_owned(),
            });
        }
        let Some(spec) = import_spec(field) else {
            return Err(WasmError::ForbiddenImport {
                module: bounded(module_name, MAX_NAME_BYTES),
                name: bounded(field, MAX_NAME_BYTES),
                reason:
                    "unknown import; only the documented `trit` scene host functions are allowed"
                        .to_owned(),
            });
        };
        let ExternType::Func(func) = import.ty() else {
            return Err(WasmError::ForbiddenImport {
                module: bounded(module_name, MAX_NAME_BYTES),
                name: bounded(field, MAX_NAME_BYTES),
                reason: "import must be a function; memories, tables and globals are forbidden"
                    .to_owned(),
            });
        };
        if func.params() != spec.params || !func.results().is_empty() {
            return Err(WasmError::ForbiddenImport {
                module: bounded(module_name, MAX_NAME_BYTES),
                name: bounded(field, MAX_NAME_BYTES),
                reason: format!("signature mismatch; expected {}", spec.signature),
            });
        }
        if spec.uses_memory {
            uses_memory = true;
        }
    }
    Ok(uses_memory)
}

/// Static check of exports: optional `memory` (required when a byte-range import is used),
/// optional `on_load: () -> ()` and optional `on_tick: (i64) -> ()`.
pub(super) fn validate_exports(
    module: &Module,
    requires_memory: bool,
) -> Result<(bool, bool, bool), WasmError> {
    let mut has_memory = false;
    if let Some(ty) = module.get_export("memory") {
        if ty.memory().is_none() {
            return Err(WasmError::InvalidExport {
                name: "memory".to_owned(),
                detail: "export `memory` must be a linear memory".to_owned(),
            });
        }
        has_memory = true;
    }
    if requires_memory && !has_memory {
        return Err(WasmError::InvalidExport {
            name: "memory".to_owned(),
            detail: "export `memory` is required when a byte-range scene import is used".to_owned(),
        });
    }
    let mut has_on_load = false;
    if let Some(ty) = module.get_export("on_load") {
        match ty.func() {
            Some(func) if func_matches(func, &[]) => has_on_load = true,
            _ => {
                return Err(WasmError::InvalidExport {
                    name: "on_load".to_owned(),
                    detail: "export `on_load` must have type () -> ()".to_owned(),
                });
            }
        }
    }
    let mut has_on_tick = false;
    if let Some(ty) = module.get_export("on_tick") {
        match ty.func() {
            Some(func) if func_matches(func, &[ValType::I64]) => has_on_tick = true,
            _ => {
                return Err(WasmError::InvalidExport {
                    name: "on_tick".to_owned(),
                    detail: "export `on_tick` must have type (i64) -> ()".to_owned(),
                });
            }
        }
    }
    Ok((has_memory, has_on_load, has_on_tick))
}
