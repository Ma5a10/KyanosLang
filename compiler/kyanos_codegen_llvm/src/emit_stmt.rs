// Copyright (c) 2026 ma5a10
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pass 2 LLVM IR emission for module initialization, functions, and statements.

use kyanos_ast::{
    BindingTarget, Block, Decl, DeclKind, FunctionDecl, SourceElement, Span, Stmt, StmtKind,
    VariableStmt,
};
use kyanos_sema::{Resolution, SymbolKind, Ty};

use crate::context::{CodegenCtx, CurrentFnState, LocalSlot};
use crate::emit_expr::{emit_expr_discard, emit_rvalue};
use crate::error::CodegenError;
use crate::mangle;
use crate::types::LoweredType;

/// Emits LLVM IR bodies for `__kyanos_module_init` and all top-level functions.
pub(crate) fn emit_module_bodies<'ctx, 'a>(
    ctx: &mut CodegenCtx<'ctx, 'a>,
) -> Result<(), CodegenError> {
    emit_module_init(ctx)?;

    for element in &ctx.program.elements {
        match element {
            SourceElement::Decl(decl) => {
                if let DeclKind::Function(func) = &decl.kind {
                    emit_function(ctx, decl, func)?;
                }
            }
            SourceElement::Stmt(stmt) => {
                if let StmtKind::Decl(decl) = &stmt.kind {
                    if let DeclKind::Function(func) = &decl.kind {
                        emit_function(ctx, decl, func)?;
                    }
                }
            }
            SourceElement::Import(_) | SourceElement::Export(_) => {}
        }
    }

    Ok(())
}

/// Emits `void @__kyanos_module_init()` with an idempotency guard for top-level vars and statements.
fn emit_module_init(ctx: &mut CodegenCtx<'_, '_>) -> Result<(), CodegenError> {
    let init_fn = ctx.module_init_fn.ok_or_else(|| {
        CodegenError::ir_generation("missing `__kyanos_module_init` declaration", Span::DUMMY)
    })?;
    let done_global = ctx.module_init_done.ok_or_else(|| {
        CodegenError::ir_generation("missing `__kyanos_module_init_done` global", Span::DUMMY)
    })?;

    let entry_bb = ctx.context.append_basic_block(init_fn, "entry");
    let body_bb = ctx.context.append_basic_block(init_fn, "init_body");
    let done_bb = ctx.context.append_basic_block(init_fn, "done");

    let bool_ty = ctx.context.bool_type();
    ctx.builder.position_at_end(entry_bb);
    let done_val = ctx
        .builder
        .build_load(bool_ty, done_global.as_pointer_value(), "init_done")
        .map_err(|err| {
            CodegenError::ir_generation(
                format!("failed to load module init guard: {err}"),
                Span::DUMMY,
            )
        })?
        .into_int_value();
    ctx.builder
        .build_conditional_branch(done_val, done_bb, body_bb)
        .map_err(|err| {
            CodegenError::ir_generation(
                format!("failed to branch on module init guard: {err}"),
                Span::DUMMY,
            )
        })?;

    ctx.builder.position_at_end(body_bb);
    ctx.builder
        .build_store(done_global.as_pointer_value(), bool_ty.const_int(1, false))
        .map_err(|err| {
            CodegenError::ir_generation(
                format!("failed to store module init guard: {err}"),
                Span::DUMMY,
            )
        })?;

    ctx.current_fn = Some(CurrentFnState {
        fn_value: init_fn,
        ret_ty: ctx.model.types.void(),
        entry_bb,
    });
    ctx.locals.clear();

    // Spill incoming SSA parameters into entry-block `alloca` slots keyed by `SymbolId`.
    let res = (|| -> Result<(), CodegenError> {
        for element in &ctx.program.elements {
            if ctx.current_block_terminated() {
                break;
            }
            match element {
                SourceElement::Decl(decl) => {
                    if let DeclKind::Variable(vs) = &decl.kind {
                        emit_global_var_inits(ctx, vs)?;
                    }
                }
                SourceElement::Stmt(stmt) => match &stmt.kind {
                    StmtKind::Variable(vs) => emit_global_var_inits(ctx, vs)?,
                    StmtKind::Decl(decl) => {
                        if let DeclKind::Variable(vs) = &decl.kind {
                            emit_global_var_inits(ctx, vs)?;
                        }
                    }
                    StmtKind::Empty => {}
                    _ => emit_stmt(ctx, stmt)?,
                },
                SourceElement::Import(_) | SourceElement::Export(_) => {}
            }
        }

        // Seal an unterminated trailing block according to the semantic return type.
        if !ctx.current_block_terminated() {
            ctx.builder
                .build_unconditional_branch(done_bb)
                .map_err(|err| {
                    CodegenError::ir_generation(
                        format!("failed to branch to module init exit: {err}"),
                        Span::DUMMY,
                    )
                })?;
        }

        ctx.builder.position_at_end(done_bb);
        ctx.builder.build_return(None).map_err(|err| {
            CodegenError::ir_generation(
                format!("failed to emit return in `__kyanos_module_init`: {err}"),
                Span::DUMMY,
            )
        })?;
        Ok(())
    })();

    ctx.locals.clear();
    ctx.current_fn = None;
    res
}

/// Emits runtime initializer assignments for module-level `let`/`const` declarations.
fn emit_global_var_inits(
    ctx: &mut CodegenCtx<'_, '_>,
    vs: &VariableStmt,
) -> Result<(), CodegenError> {
    for vd in &vs.declarations {
        if ctx.current_block_terminated() {
            break;
        }
        match &vd.target {
            BindingTarget::Ident(ident) => {
                if let Some(init) = &vd.init {
                    let val = emit_rvalue(ctx, init)?;
                    if ctx.current_block_terminated() {
                        break;
                    }
                    let sym_id = ctx.resolve_span_symbol(ident.span, "global variable")?;
                    let slot = ctx.globals.get(&sym_id).copied().ok_or_else(|| {
                        CodegenError::semantic_inconsistency(
                            format!("global variable `{}` was not declared", ident.as_str()),
                            ident.span,
                        )
                    })?;
                    ctx.builder
                        .build_store(slot.global.as_pointer_value(), val)
                        .map_err(|err| {
                            CodegenError::ir_generation(
                                format!("failed to initialize global `{}`: {err}", ident.as_str()),
                                vd.span,
                            )
                        })?;
                }
            }
            BindingTarget::Wildcard(_) => {
                if let Some(init) = &vd.init {
                    emit_expr_discard(ctx, init)?;
                }
            }
            BindingTarget::Tuple { .. } | BindingTarget::Object { .. } => {
                return Err(CodegenError::unsupported(
                    "destructuring variable declarations are not supported in codegen MVP",
                    vd.span,
                ));
            }
        }
    }
    Ok(())
}

/// Emits the LLVM IR body for a declared top-level function.
///
/// Looks up the Pass 1 `FunctionValue` and semantic signature, sets up an `entry` basic block,
/// and spills all named parameters into entry-block `alloca` slots (supporting mutability, `&param`,
/// and `mem2reg` promotion). For `main`, emits an initial call to `__kyanos_module_init` before
/// lowering the body so module globals are initialized once. Unterminated function exits emit
/// `ret void` for `void`, `unreachable` for `never`, or `E6003` for non-void functions, and
/// `ctx.locals` / `ctx.current_fn` are always cleared before returning.
fn emit_function<'ctx, 'a>(
    ctx: &mut CodegenCtx<'ctx, 'a>,
    decl: &'a Decl,
    func: &'a FunctionDecl,
) -> Result<(), CodegenError> {
    let fn_sym = match ctx.entry_module().resolution(decl.id) {
        Some(Resolution::Symbol(sym_id)) => sym_id,
        _ => ctx.resolve_span_symbol(func.name.span, "function declaration")?,
    };
    let fn_val = ctx.functions.get(&fn_sym).copied().ok_or_else(|| {
        CodegenError::semantic_inconsistency(
            format!(
                "function `{}` was not declared in Pass 1",
                func.name.as_str()
            ),
            decl.span,
        )
    })?;
    let fn_ty_id = ctx.resolve_symbol_type(fn_sym, decl.span)?;
    let ret_ty = match ctx.model.types.get(fn_ty_id) {
        Ty::Function(f) => f.ret,
        _ => {
            return Err(CodegenError::semantic_inconsistency(
                format!("expected function type for `{}`", func.name.as_str()),
                decl.span,
            ));
        }
    };
    let param_syms = match &ctx.model.symbols.get(fn_sym).kind {
        SymbolKind::Function { params, .. } => params.clone(),
        _ => {
            return Err(CodegenError::semantic_inconsistency(
                format!("symbol `{}` is not a function", func.name.as_str()),
                decl.span,
            ));
        }
    };
    if param_syms.len() != func.params.params.len() {
        return Err(CodegenError::semantic_inconsistency(
            format!(
                "parameter symbol count mismatch for `{}`",
                func.name.as_str()
            ),
            func.params.span,
        ));
    }
    let body = func.body.as_ref().ok_or_else(|| {
        CodegenError::unsupported(
            "bodyless function declarations are not supported in codegen MVP",
            func.span,
        )
    })?;

    let entry_bb = ctx.context.append_basic_block(fn_val, "entry");
    ctx.builder.position_at_end(entry_bb);

    ctx.current_fn = Some(CurrentFnState {
        fn_value: fn_val,
        ret_ty,
        entry_bb,
    });
    ctx.locals.clear();

    // Spill incoming SSA parameters into entry-block `alloca` slots keyed by `SymbolId`.
    let res = (|| -> Result<(), CodegenError> {
        for (idx, (param_ast, &param_sym)) in
            func.params.params.iter().zip(param_syms.iter()).enumerate()
        {
            match &param_ast.target {
                BindingTarget::Ident(ident) => {
                    let param_ty_id = ctx.resolve_symbol_type(param_sym, param_ast.span)?;
                    let basic_ty = ctx.types.lower_basic_type(param_ty_id, param_ast.span)?;
                    let slot_ptr = ctx.create_entry_block_alloca(basic_ty, ident.as_str())?;
                    let param_val = fn_val.get_nth_param(idx as u32).ok_or_else(|| {
                        CodegenError::ir_generation(
                            format!("missing LLVM parameter #{idx} on `{}`", func.name.as_str()),
                            param_ast.span,
                        )
                    })?;
                    ctx.builder
                        .build_store(slot_ptr, param_val)
                        .map_err(|err| {
                            CodegenError::ir_generation(
                                format!("failed to spill parameter `{}`: {err}", ident.as_str()),
                                param_ast.span,
                            )
                        })?;
                    ctx.locals.insert(
                        param_sym,
                        LocalSlot {
                            ptr: slot_ptr,
                            ty: basic_ty,
                        },
                    );
                }
                BindingTarget::Wildcard(_) => {}
                BindingTarget::Tuple { .. } | BindingTarget::Object { .. } => {
                    return Err(CodegenError::unsupported(
                        "destructuring parameters are not supported in codegen MVP",
                        param_ast.span,
                    ));
                }
            }
        }

        // Automatically run module initialization at `main` entry (guarded against re-execution).
        if func.name.as_str() == mangle::MAIN_FN {
            let init_fn = ctx.module_init_fn.ok_or_else(|| {
                CodegenError::ir_generation("missing `__kyanos_module_init` declaration", func.span)
            })?;
            ctx.builder.build_call(init_fn, &[], "").map_err(|err| {
                CodegenError::ir_generation(
                    format!("failed to emit `__kyanos_module_init` call in `main`: {err}"),
                    func.span,
                )
            })?;
        }

        emit_block(ctx, body)?;

        // Seal an unterminated trailing block according to the semantic return type.
        if !ctx.current_block_terminated() {
            match ctx.types.lower_type(ret_ty, func.span)? {
                LoweredType::Void => {
                    ctx.builder.build_return(None).map_err(|err| {
                        CodegenError::ir_generation(
                            format!("failed to emit implicit `ret void`: {err}"),
                            func.span,
                        )
                    })?;
                }
                LoweredType::Never => {
                    ctx.builder.build_unreachable().map_err(|err| {
                        CodegenError::ir_generation(
                            format!("failed to emit `unreachable` in `never` function: {err}"),
                            func.span,
                        )
                    })?;
                }
                LoweredType::Basic(_) => {
                    return Err(CodegenError::ir_generation(
                        format!(
                            "non-void function `{}` may exit without returning a value",
                            func.name.as_str()
                        ),
                        func.span,
                    ));
                }
            }
        }

        Ok(())
    })();

    ctx.locals.clear();
    ctx.current_fn = None;
    res
}

/// Emits all statements in `block`, stopping early if the active basic block terminates.
pub(crate) fn emit_block(ctx: &mut CodegenCtx<'_, '_>, block: &Block) -> Result<(), CodegenError> {
    for stmt in &block.statements {
        if ctx.current_block_terminated() {
            break;
        }
        emit_stmt(ctx, stmt)?;
    }
    Ok(())
}

/// Emits LLVM IR for a single statement inside a function or module initializer.
pub(crate) fn emit_stmt(ctx: &mut CodegenCtx<'_, '_>, stmt: &Stmt) -> Result<(), CodegenError> {
    if ctx.current_block_terminated() {
        return Ok(());
    }

    match &stmt.kind {
        StmtKind::Block(block) => emit_block(ctx, block),
        StmtKind::Variable(vs) => emit_local_var_stmt(ctx, vs),
        StmtKind::Decl(decl) => match &decl.kind {
            DeclKind::Variable(vs) => emit_local_var_stmt(ctx, vs),
            DeclKind::TypeAlias(_) => Ok(()),
            DeclKind::Function(_) => Err(CodegenError::unsupported(
                "nested function declarations are not supported in codegen MVP",
                decl.span,
            )),
            DeclKind::Struct(_) => Err(CodegenError::unsupported(
                "`struct` code generation is not yet implemented (scheduled for Phase 4)",
                decl.span,
            )),
            DeclKind::Class(_)
            | DeclKind::Interface(_)
            | DeclKind::Enum(_)
            | DeclKind::Using(_)
            | DeclKind::ExternBlock(_)
            | DeclKind::SingleExtern(_) => Err(CodegenError::unsupported(
                "local declaration is not supported in codegen MVP",
                decl.span,
            )),
            DeclKind::Error => Err(CodegenError::semantic_inconsistency(
                "cannot generate code for parser error declaration",
                decl.span,
            )),
        },
        StmtKind::Return(ret) => {
            if let Some(val_expr) = &ret.value {
                let raw_ty = ctx.resolve_node_type(val_expr.id, val_expr.span)?;
                let canon_ty = ctx.canonical_ty(raw_ty, val_expr.span)?;
                if canon_ty == ctx.model.types.void() || canon_ty == ctx.model.types.never() {
                    emit_expr_discard(ctx, val_expr)?;
                    // Seal an unterminated trailing block according to the semantic return type.
                    if !ctx.current_block_terminated() {
                        ctx.builder.build_return(None).map_err(|err| {
                            CodegenError::ir_generation(
                                format!("failed to emit void `ret`: {err}"),
                                ret.span,
                            )
                        })?;
                    }
                } else {
                    let val = emit_rvalue(ctx, val_expr)?;
                    // Seal an unterminated trailing block according to the semantic return type.
                    if !ctx.current_block_terminated() {
                        ctx.builder.build_return(Some(&val)).map_err(|err| {
                            CodegenError::ir_generation(
                                format!("failed to emit `ret`: {err}"),
                                ret.span,
                            )
                        })?;
                    }
                }
            } else {
                ctx.builder.build_return(None).map_err(|err| {
                    CodegenError::ir_generation(
                        format!("failed to emit void `ret`: {err}"),
                        ret.span,
                    )
                })?;
            }
            Ok(())
        }
        StmtKind::Expr(expr) => emit_expr_discard(ctx, expr),
        StmtKind::Empty | StmtKind::Debugger => Ok(()),
        StmtKind::If(_)
        | StmtKind::While(_)
        | StmtKind::DoWhile(_)
        | StmtKind::For(_)
        | StmtKind::Labeled(_)
        | StmtKind::Break(_)
        | StmtKind::Continue(_) => Err(CodegenError::unsupported(
            "control-flow statements are not yet implemented (scheduled for Phase 3)",
            stmt.span,
        )),
        StmtKind::Switch(_) => Err(CodegenError::unsupported(
            "`switch` statements are not supported in codegen MVP",
            stmt.span,
        )),
        StmtKind::Using(_) => Err(CodegenError::unsupported(
            "`using` statements are not supported in codegen MVP",
            stmt.span,
        )),
        StmtKind::Defer(_) => Err(CodegenError::unsupported(
            "`defer` statements are not supported in codegen MVP",
            stmt.span,
        )),
        StmtKind::Unsafe(_) => Err(CodegenError::unsupported(
            "`unsafe` blocks are not supported in codegen MVP",
            stmt.span,
        )),
        StmtKind::Error => Err(CodegenError::semantic_inconsistency(
            "cannot generate code for parser error statement",
            stmt.span,
        )),
    }
}

/// Allocates entry-block `alloca` slots and emits initializers for local `let`/`const` bindings.
fn emit_local_var_stmt(
    ctx: &mut CodegenCtx<'_, '_>,
    vs: &VariableStmt,
) -> Result<(), CodegenError> {
    for vd in &vs.declarations {
        if ctx.current_block_terminated() {
            break;
        }
        match &vd.target {
            BindingTarget::Ident(ident) => {
                let sym_id = ctx.resolve_span_symbol(ident.span, "local variable")?;
                let ty_id = ctx.resolve_symbol_type(sym_id, vd.span)?;
                let basic_ty = ctx.types.lower_basic_type(ty_id, vd.span)?;

                let init_val = match &vd.init {
                    Some(init_expr) => emit_rvalue(ctx, init_expr)?,
                    None => basic_ty.const_zero(),
                };
                if ctx.current_block_terminated() {
                    break;
                }

                let slot_ptr = ctx.create_entry_block_alloca(basic_ty, ident.as_str())?;
                ctx.builder.build_store(slot_ptr, init_val).map_err(|err| {
                    CodegenError::ir_generation(
                        format!("failed to store local variable `{}`: {err}", ident.as_str()),
                        vd.span,
                    )
                })?;
                ctx.locals.insert(
                    sym_id,
                    LocalSlot {
                        ptr: slot_ptr,
                        ty: basic_ty,
                    },
                );
            }
            BindingTarget::Wildcard(_) => {
                if let Some(init_expr) = &vd.init {
                    emit_expr_discard(ctx, init_expr)?;
                }
            }
            BindingTarget::Tuple { .. } | BindingTarget::Object { .. } => {
                return Err(CodegenError::unsupported(
                    "destructuring variable declarations are not supported in codegen MVP",
                    vd.span,
                ));
            }
        }
    }
    Ok(())
}
