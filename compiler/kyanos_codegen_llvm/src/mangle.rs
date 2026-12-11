// Copyright (c) 2026 ma5a10
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Deterministic LLVM symbol name mangling for single-module MVP code generation.

/// Unmangled entry point function name expected by the native linker and JIT runner.
pub const MAIN_FN: &str = "main";

/// Synthesized module initialization function executing top-level bindings and statements.
pub const MODULE_INIT_FN: &str = "__kyanos_module_init";

/// Guard flag preventing duplicate execution of [`MODULE_INIT_FN`].
pub const MODULE_INIT_DONE_GLOBAL: &str = "__kyanos_module_init_done";

/// Returns the LLVM symbol name for a top-level Kyanos function.
///
/// Preserves `"main"` as the entry point while prefixing all other functions with `__ky_fn_`
/// to prevent collisions with C runtime and system library symbols.
#[inline]
pub fn mangle_function(name: &str) -> String {
    if name == MAIN_FN {
        MAIN_FN.to_string()
    } else {
        format!("__ky_fn_{name}")
    }
}

/// Returns the LLVM global variable symbol name for a module-level `let` or `const` binding.
#[inline]
pub fn mangle_global(name: &str) -> String {
    format!("__ky_global_{name}")
}

/// Returns the named LLVM struct type identifier for a Kyanos `struct` declaration.
#[inline]
pub fn mangle_struct_type(struct_name: &str) -> String {
    format!("__ky_struct_{struct_name}")
}

/// Returns the LLVM symbol name for a `struct` constructor (`void(ptr %this, ...)`).
#[inline]
pub fn mangle_struct_ctor(struct_name: &str) -> String {
    format!("__ky_struct_{struct_name}__ctor")
}

/// Returns the LLVM symbol name for a `struct` instance method (`Ret(ptr %this, ...)`).
#[inline]
pub fn mangle_struct_method(struct_name: &str, method_name: &str) -> String {
    format!("__ky_struct_{struct_name}__{method_name}")
}

/// Returns the LLVM symbol name for a `struct` static method.
#[inline]
pub fn mangle_struct_static_method(struct_name: &str, method_name: &str) -> String {
    format!("__ky_struct_{struct_name}__static__{method_name}")
}

/// Returns the LLVM global variable symbol name for a `struct` static field.
#[inline]
pub fn mangle_struct_static_field(struct_name: &str, field_name: &str) -> String {
    format!("__ky_struct_{struct_name}__static__{field_name}")
}
