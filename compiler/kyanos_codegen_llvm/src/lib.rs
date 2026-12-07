// Copyright (c) 2026 ma5a10
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! LLVM IR code generation for the Kyanos programming language.

use inkwell::context::Context;
use inkwell::module::Module;
use inkwell::targets::{InitializationConfig, Target};
use inkwell::values::ValueKind;
use inkwell::OptimizationLevel;

/// LLVM IR code generator backed by `inkwell`.
#[derive(Debug, Default, Clone, Copy)]
pub struct CodeGenerator;

impl CodeGenerator {
    /// Creates a new [`CodeGenerator`] instance.
    pub const fn new() -> Self {
        Self
    }

    /// Generates and verifies a minimal LLVM IR module containing `add` and `main` functions.
    pub fn emit_smoke_ir(&self, module_name: &str) -> Result<String, String> {
        let context = Context::create();
        let module = build_smoke_module(&context, module_name)?;
        Ok(module.print_to_string().to_string())
    }

    /// JIT-compiles the minimal `add` function and executes `add(a, b)` via `ExecutionEngine`.
    pub fn run_smoke_jit(&self, a: i32, b: i32) -> Result<i32, String> {
        Target::initialize_native(&InitializationConfig::default())
            .map_err(|err| format!("failed to initialize native LLVM target: {err}"))?;

        let context = Context::create();
        let module = build_smoke_module(&context, "kyanos_smoke_jit")?;
        let execution_engine = module
            .create_jit_execution_engine(OptimizationLevel::None)
            .map_err(|err| format!("failed to create JIT execution engine: {err}"))?;

        type AddFn = unsafe extern "C" fn(i32, i32) -> i32;
        // SAFETY: The `add` function signature in `build_smoke_module` matches `extern "C" fn(i32, i32) -> i32`.
        let add_fn = unsafe {
            execution_engine
                .get_function::<AddFn>("add")
                .map_err(|err| format!("failed to look up JIT function `add`: {err:?}"))?
        };

        // SAFETY: Calling the verified JIT-compiled `add` function with two `i32` arguments is sound.
        Ok(unsafe { add_fn.call(a, b) })
    }
}

/// Builds and verifies a minimal LLVM module with `add(i32, i32) -> i32` and `main() -> i32`.
fn build_smoke_module<'ctx>(
    context: &'ctx Context,
    module_name: &str,
) -> Result<Module<'ctx>, String> {
    let module = context.create_module(module_name);
    let builder = context.create_builder();
    let i32_ty = context.i32_type();

    // Define `i32 @add(i32 %a, i32 %b)`.
    let add_fn_ty = i32_ty.fn_type(&[i32_ty.into(), i32_ty.into()], false);
    let add_fn = module.add_function("add", add_fn_ty, None);
    let add_entry = context.append_basic_block(add_fn, "entry");
    builder.position_at_end(add_entry);

    let lhs = add_fn
        .get_nth_param(0)
        .ok_or_else(|| "missing first parameter on `add`".to_string())?
        .into_int_value();
    let rhs = add_fn
        .get_nth_param(1)
        .ok_or_else(|| "missing second parameter on `add`".to_string())?
        .into_int_value();
    let sum = builder
        .build_int_add(lhs, rhs, "sum")
        .map_err(|err| format!("failed to build `add` instruction: {err}"))?;
    builder
        .build_return(Some(&sum))
        .map_err(|err| format!("failed to build `ret` in `add`: {err}"))?;

    // Define `i32 @main()` calling `add(20, 22)`.
    let main_fn_ty = i32_ty.fn_type(&[], false);
    let main_fn = module.add_function("main", main_fn_ty, None);
    let main_entry = context.append_basic_block(main_fn, "entry");
    builder.position_at_end(main_entry);

    let arg0 = i32_ty.const_int(20, false);
    let arg1 = i32_ty.const_int(22, false);
    let call = builder
        .build_call(add_fn, &[arg0.into(), arg1.into()], "call_add")
        .map_err(|err| format!("failed to build call to `add`: {err}"))?;
    let call_val = match call.try_as_basic_value() {
        ValueKind::Basic(val) => val,
        ValueKind::Instruction(_) => {
            return Err("expected basic return value from `add` call".to_string());
        }
    };
    builder
        .build_return(Some(&call_val))
        .map_err(|err| format!("failed to build `ret` in `main`: {err}"))?;

    module
        .verify()
        .map_err(|err| format!("LLVM module verification failed: {err}"))?;

    Ok(module)
}
