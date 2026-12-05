// Copyright (c) 2026 ma5a10
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use kyanos_sema::{PreludeSymbols, PrimitiveTy, SemanticModel, SymbolTable, Ty, TypeInterner};

#[test]
fn test_prelude_registers_core_types_and_members() {
    let mut types = TypeInterner::new();
    let mut symbols = SymbolTable::new();
    let prelude = PreludeSymbols::register(&mut symbols, &mut types);
    let scope = symbols.prelude_scope();

    assert_eq!(symbols.lookup(scope, "Object"), Some(prelude.object));
    assert_eq!(symbols.lookup(scope, "object"), Some(prelude.object_alias));
    assert_eq!(
        symbols.get(prelude.object_alias).ty,
        Some(prelude.object_ty)
    );
    assert!(prelude.is_object(prelude.object_ty));

    assert_eq!(symbols.lookup(scope, "Option"), Some(prelude.option));
    assert_eq!(symbols.lookup(scope, "None"), Some(prelude.option_none));
    assert_eq!(symbols.lookup(scope, "Some"), Some(prelude.option_some));

    assert_eq!(symbols.lookup(scope, "Result"), Some(prelude.result));
    assert_eq!(symbols.lookup(scope, "Ok"), Some(prelude.result_ok));
    assert_eq!(symbols.lookup(scope, "Err"), Some(prelude.result_err));
    assert_eq!(
        symbols.lookup_member(prelude.result, "unwrapOr"),
        Some(prelude.result_unwrap_or)
    );

    assert_eq!(symbols.lookup(scope, "Array"), Some(prelude.array));
    assert_eq!(
        symbols.get(prelude.array_length).ty,
        Some(types.i32()),
        "Array<T>.length must be int (i32)"
    );
    assert_eq!(
        symbols.get(prelude.string_length).ty,
        Some(types.i32()),
        "string.length must be int (i32)"
    );
    assert_eq!(
        symbols.get(prelude.map_size).ty,
        Some(types.i32()),
        "Map<K, V>.size must be int (i32)"
    );

    assert_eq!(symbols.lookup(scope, "console"), Some(prelude.console));
    assert_eq!(
        symbols.lookup_member(prelude.console_type, "log"),
        Some(prelude.console_log)
    );
    assert_eq!(symbols.lookup(scope, "panic"), Some(prelude.panic));
}

#[test]
fn test_sugar_helpers_and_primitive_member_lookup() {
    let mut types = TypeInterner::new();
    let mut symbols = SymbolTable::new();
    let prelude = PreludeSymbols::register(&mut symbols, &mut types);

    let i32_ty = types.i32();
    let str_ty = types.string();

    let opt_int = prelude.option_ty(&mut types, i32_ty);
    assert_eq!(prelude.as_option(&types, opt_int), Some(i32_ty));

    let arr_str = prelude.array_ty(&mut types, str_ty);
    assert_eq!(prelude.as_array(&types, arr_str), Some(str_ty));

    let map_si = prelude.map_ty(&mut types, str_ty, i32_ty);
    assert_eq!(prelude.as_map(&types, map_si), Some((str_ty, i32_ty)));

    assert_eq!(
        prelude.lookup_primitive_member(&symbols, PrimitiveTy::String, "length"),
        Some(prelude.string_length)
    );
    assert_eq!(
        prelude.lookup_primitive_member(&symbols, PrimitiveTy::String, "toString"),
        Some(prelude.object_to_string)
    );
    assert_eq!(
        prelude.lookup_primitive_member(&symbols, PrimitiveTy::I32, "toString"),
        Some(prelude.object_to_string)
    );
    assert_eq!(
        prelude.lookup_primitive_member(&symbols, PrimitiveTy::Void, "toString"),
        None
    );
}

#[test]
fn test_prelude_function_signatures() {
    let model = SemanticModel::new();

    // Verify console.log(...args: Object[]): void
    let log_ty = model.symbols.get(model.prelude.console_log).ty.unwrap();
    match model.types.get(log_ty) {
        Ty::Function(func) => {
            assert_eq!(func.params.len(), 1);
            assert!(func.params[0].is_rest);
            assert_eq!(func.ret, model.types.void());
            assert_eq!(
                model.prelude.as_array(&model.types, func.params[0].ty),
                Some(model.prelude.object_ty)
            );
        }
        other => panic!("expected FunctionTy for console.log, got {:?}", other),
    }

    // Verify panic(message: string): never
    let panic_ty = model.symbols.get(model.prelude.panic).ty.unwrap();
    match model.types.get(panic_ty) {
        Ty::Function(func) => {
            assert_eq!(func.params.len(), 1);
            assert_eq!(func.params[0].ty, model.types.string());
            assert_eq!(func.ret, model.types.never());
        }
        other => panic!("expected FunctionTy for panic, got {:?}", other),
    }
}
