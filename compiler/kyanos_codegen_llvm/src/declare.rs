// Copyright (c) 2026 ma5a10
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pass 1 LLVM declaration pass for module init helpers, functions, and globals.

use inkwell::module::Linkage;
use kyanos_ast::{BindingTarget, Decl, DeclKind, FunctionDecl, SourceElement, StmtKind, VariableStmt};
use kyanos_sema::{Resolution, Ty};

use crate::context::{CodegenCtx, GlobalSlot};
use crate::error::CodegenError;
use crate::mangle;

/// Declares module init symbols, top-level functions, and global variables in the LLVM module.
pub(crate) fn declare_module<'ctx, 'a>(ctx: &mut CodegenCtx<'ctx, 'a>) -> Result<(), CodegenError> {
    declare_module_init_symbols(ctx);

    for element in &ctx.program.elements {
        match element {
            SourceElement::Import(imp) => {
                return Err(CodegenError::unsupported(
                    "`import` declarations are not supported in codegen MVP",
                    imp.span,
                ));
            }
            SourceElement::Export(exp) => {
                return Err(CodegenError::unsupported(
                    "`export` declarations are not supported in codegen MVP",
                    exp.span,
                ));
            }
            SourceElement::Decl(decl) => declare_top_level_decl(ctx, decl)?,
            SourceElement::Stmt(stmt) => match &stmt.kind {
                StmtKind::Empty => {}
                StmtKind::Decl(decl) => declare_top_level_decl(ctx, decl)?,
                StmtKind::Variable(vs) => declare_global_vars(ctx, vs)?,
                StmtKind::Using(_) => {
                    return Err(CodegenError::unsupported(
                        "`using` statements are not supported in codegen MVP",
                        stmt.span,
                    ));
                }
                StmtKind::Defer(_) => {
                    return Err(CodegenError::unsupported(
                        "`defer` statements are not supported in codegen MVP",
                        stmt.span,
                    ));
                }
                StmtKind::Unsafe(_) => {
                    return Err(CodegenError::unsupported(
                        "`unsafe` blocks are not supported in codegen MVP",
                        stmt.span,
                    ));
                }
                StmtKind::Switch(_) => {
                    return Err(CodegenError::unsupported(
                        "`switch` statements are not supported in codegen MVP",
                        stmt.span,
                    ));
                }
                StmtKind::If(_)
                | StmtKind::While(_)
                | StmtKind::DoWhile(_)
                | StmtKind::For(_)
                | StmtKind::Labeled(_)
                | StmtKind::Break(_)
                | StmtKind::Continue(_) => {
                    return Err(CodegenError::unsupported(
                        "control-flow statements are not yet implemented (scheduled for Phase 3)",
                        stmt.span,
                    ));
                }
                StmtKind::Error => {
                    return Err(CodegenError::semantic_inconsistency(
                        "cannot generate code for parser error statement",
                        stmt.span,
                    ));
                }
                _ => {}
            },
        }
    }

    Ok(())
}

/// Declares the idempotency guard global and synthesized `__kyanos_module_init` function.
fn declare_module_init_symbols(ctx: &mut CodegenCtx<'_, '_>) {
    let bool_ty = ctx.context.bool_type();
    let done_global =
        ctx.module
            .add_global(bool_ty, None, mangle::MODULE_INIT_DONE_GLOBAL);
    done_global.set_linkage(Linkage::Internal);
    done_global.set_initializer(&bool_ty.const_zero());
    done_global.set_constant(false);
    ctx.module_init_done = Some(done_global);

    let init_fn_ty = ctx.context.void_type().fn_type(&[], false);
    let init_fn = ctx
        .module
        .add_function(mangle::MODULE_INIT_FN, init_fn_ty, None);
    ctx.module_init_fn = Some(init_fn);
}

/// Dispatches a top-level declaration node during Pass 1.
fn declare_top_level_decl<'ctx, 'a>(
    ctx: &mut CodegenCtx<'ctx, 'a>,
    decl: &'a Decl,
) -> Result<(), CodegenError> {
    match &decl.kind {
        DeclKind::TypeAlias(_) => Ok(()),
        DeclKind::Function(func) => declare_function(ctx, decl, func),
        DeclKind::Variable(vs) => declare_global_vars(ctx, vs),
        DeclKind::Struct(_) => Err(CodegenError::unsupported(
            "`struct` code generation is not yet implemented (scheduled for Phase 4)",
            decl.span,
        )),
        DeclKind::Class(_) => Err(CodegenError::unsupported(
            "`class` declarations are not supported in codegen MVP",
            decl.span,
        )),
        DeclKind::Interface(_) => Err(CodegenError::unsupported(
            "`interface` declarations are not supported in codegen MVP",
            decl.span,
        )),
        DeclKind::Enum(_) => Err(CodegenError::unsupported(
            "`enum` declarations are not supported in codegen MVP",
            decl.span,
        )),
        DeclKind::Using(_) => Err(CodegenError::unsupported(
            "`using` declarations are not supported in codegen MVP",
            decl.span,
        )),
        DeclKind::ExternBlock(_) | DeclKind::SingleExtern(_) => Err(CodegenError::unsupported(
            "`extern` C-FFI declarations are not supported in codegen MVP",
            decl.span,
        )),
        DeclKind::Error => Err(CodegenError::semantic_inconsistency(
            "cannot generate code for parser error declaration",
            decl.span,
        )),
    }
}

/// Validates and declares an LLVM function signature for `func` in Pass 1.
fn declare_function<'ctx, 'a>(
    ctx: &mut CodegenCtx<'ctx, 'a>,
    decl: &'a Decl,
    func: &'a FunctionDecl,
) -> Result<(), CodegenError> {
    if func.is_async {
        return Err(CodegenError::unsupported(
            "`async` functions are not supported in codegen MVP",
            func.span,
        ));
    }
    if func.type_parameters.is_some() {
        return Err(CodegenError::unsupported(
            "generic functions are not supported in codegen MVP",
            func.span,
        ));
    }
    if func.params.rest.is_some() {
        return Err(CodegenError::unsupported(
            "rest parameters are not supported in codegen MVP",
            func.params.span,
        ));
    }
    if func.body.is_none() {
        return Err(CodegenError::unsupported(
            "bodyless function declarations are not supported in codegen MVP",
            func.span,
        ));
    }
    for param in &func.params.params {
        match &param.target {
            BindingTarget::Ident(_) | BindingTarget::Wildcard(_) => {}
            BindingTarget::Tuple { .. } | BindingTarget::Object { .. } => {
                return Err(CodegenError::unsupported(
                    "destructuring parameters are not supported in codegen MVP",
                    param.span,
                ));
            }
        }
    }

    let fn_sym = match ctx.entry_module().resolution(decl.id) {
        Some(Resolution::Symbol(sym_id)) => sym_id,
        _ => ctx.resolve_span_symbol(func.name.span, "function declaration")?,
    };
    let fn_ty_id = ctx.resolve_symbol_type(fn_sym, decl.span)?;
    let fn_ty = match ctx.model.types.get(fn_ty_id).clone() {
        Ty::Function(f) => f,
        _ => {
            return Err(CodegenError::semantic_inconsistency(
                format!(
                    "expected function signature type for `{}`",
                    func.name.as_str()
                ),
                decl.span,
            ));
        }
    };

    let llvm_fn_ty = ctx.types.lower_function_type(&fn_ty, decl.span)?;
    let mangled = mangle::mangle_function(func.name.as_str());
    let fn_val = ctx.module.add_function(&mangled, llvm_fn_ty, None);

    ctx.functions.insert(fn_sym, fn_val);
    ctx.fn_decls.insert(fn_sym, func);
    Ok(())
}

/// Declares zero-initialized LLVM global variables for top-level `let`/`const` bindings.
fn declare_global_vars(
    ctx: &mut CodegenCtx<'_, '_>,
    vs: &VariableStmt,
) -> Result<(), CodegenError> {
    for vd in &vs.declarations {
        match &vd.target {
            BindingTarget::Ident(ident) => {
                let sym_id = ctx.resolve_span_symbol(ident.span, "global variable")?;
                let ty_id = ctx.resolve_symbol_type(sym_id, vd.span)?;
                let basic_ty = ctx.types.lower_basic_type(ty_id, vd.span)?;
                let mangled = mangle::mangle_global(ident.as_str());
                let global = ctx.module.add_global(basic_ty, None, &mangled);
                global.set_initializer(&basic_ty.const_zero());
                global.set_constant(false);
                ctx.globals.insert(
                    sym_id,
                    GlobalSlot {
                        global,
                        ty: basic_ty,
                    },
                );
            }
            BindingTarget::Wildcard(_) => {}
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
