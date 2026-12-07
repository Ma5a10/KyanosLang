// Copyright (c) 2026 ma5a10
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use kyanos_codegen_llvm::CodeGenerator;

/// Verifies that `inkwell` can construct, verify, and print a minimal LLVM IR module.
#[test]
fn test_llvm_smoke_emit_ir() {
    let codegen = CodeGenerator::new();
    let ir = codegen
        .emit_smoke_ir("smoke_module")
        .expect("LLVM IR smoke generation should succeed");

    assert!(
        ir.contains("define i32 @add(i32"),
        "missing @add in IR:\n{ir}"
    );
    assert!(ir.contains("add i32"), "missing integer add in IR:\n{ir}");
    assert!(
        ir.contains("define i32 @main()"),
        "missing @main in IR:\n{ir}"
    );
    assert!(
        ir.contains("call i32 @add(i32 20, i32 22)"),
        "missing call in IR:\n{ir}"
    );
}

/// Verifies that `inkwell` can JIT-compile and execute a minimal native function on this host.
#[test]
fn test_llvm_smoke_jit_execution() {
    let codegen = CodeGenerator::new();
    let result = codegen
        .run_smoke_jit(20, 22)
        .expect("LLVM JIT smoke execution should succeed");

    assert_eq!(result, 42);
}
