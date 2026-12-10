// Copyright (c) 2026 ma5a10
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pass 2 LLVM IR emission for expressions, lvalues, casts, `sizeof`, and calls.

use inkwell::intrinsics::Intrinsic;
use inkwell::module::Linkage;
use inkwell::types::{BasicTypeEnum, IntType};
use inkwell::values::{BasicMetadataValueEnum, BasicValueEnum, FunctionValue, IntValue, PointerValue};
use inkwell::{AddressSpace, FloatPredicate, IntPredicate};
use kyanos_ast::{
    Argument, AssignOp, BinaryOp, BindingTarget, Expr, ExprKind, LiteralKind, PostfixUnaryOp,
    PrefixUnaryOp, SizeofTarget, Span, TypeArguments,
};
use kyanos_sema::{PrimitiveTy, Resolution, SymbolId, SymbolKind, Ty, TyId};

use crate::context::{CodegenCtx, LocalSlot};
use crate::error::CodegenError;

/// Emits LLVM IR for `expr` in R-value position and returns its evaluated [`BasicValueEnum`].
pub(crate) fn emit_rvalue<'ctx>(
    ctx: &mut CodegenCtx<'ctx, '_>,
    expr: &Expr,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    // Handle `-N` integer/float literals directly so signed min bounds (e.g. `-128i8`) never overflow.
    if let ExprKind::UnaryPrefix {
        op: PrefixUnaryOp::Minus,
        target,
    } = &expr.kind
    {
        if let ExprKind::Literal(lit) = &target.kind {
            if let LiteralKind::Integer(int_lit) = &lit.kind {
                return emit_negated_integer_literal(ctx, expr, int_lit.value);
            }
        }
    }

    match &expr.kind {
        ExprKind::Literal(lit) => emit_literal(ctx, expr, &lit.kind),
        ExprKind::Ident(ident) => emit_ident_load(ctx, expr, ident.as_str()),
        ExprKind::Parenthesized(inner) => emit_rvalue(ctx, inner),
        ExprKind::Sequence(exprs) => {
            let Some((last, init)) = exprs.split_last() else {
                return Err(CodegenError::semantic_inconsistency(
                    "empty comma sequence expression",
                    expr.span,
                ));
            };
            for e in init {
                emit_expr_discard(ctx, e)?;
                if ctx.current_block_terminated() {
                    return Err(CodegenError::ir_generation(
                        "control flow terminated mid-sequence",
                        e.span,
                    ));
                }
            }
            emit_rvalue(ctx, last)
        }
        ExprKind::UnaryPrefix { op, target } => emit_unary_prefix(ctx, expr, *op, target),
        ExprKind::UnaryPostfix { op, target } => emit_unary_postfix(ctx, expr, *op, target),
        ExprKind::Binary { op, left, right } => emit_binary(ctx, expr, *op, left, right),
        ExprKind::Assign { op, target, value } => emit_assign(ctx, expr, *op, target, value),
        ExprKind::Cast { expr: inner, .. } => emit_cast(ctx, expr, inner),
        ExprKind::Sizeof(target) => emit_sizeof(ctx, expr, target),
        ExprKind::Call {
            callee,
            type_arguments,
            args,
        } => {
            let maybe_val = emit_call(ctx, expr, callee, type_arguments.as_deref(), args)?;
            maybe_val.ok_or_else(|| {
                CodegenError::semantic_inconsistency(
                    "`void` call expression cannot be used as a value",
                    expr.span,
                )
            })
        }
        ExprKind::Ternary { .. } => Err(CodegenError::unsupported(
            "ternary conditional expressions are not yet implemented (scheduled for Phase 3)",
            expr.span,
        )),
        ExprKind::StructInstantiation(_) | ExprKind::New { .. } | ExprKind::Member { .. } => {
            Err(CodegenError::unsupported(
                "`struct` instantiation and member access are not yet implemented (scheduled for Phase 4)",
                expr.span,
            ))
        }
        ExprKind::This
        | ExprKind::Super
        | ExprKind::Array(_)
        | ExprKind::Object(_)
        | ExprKind::ArrowFunction(_)
        | ExprKind::Switch { .. }
        | ExprKind::Unsafe(_)
        | ExprKind::PredefinedTypeMember { .. }
        | ExprKind::TemplateString(_)
        | ExprKind::Index { .. }
        | ExprKind::TypeTest { .. } => Err(CodegenError::unsupported(
            "expression form is not supported in codegen MVP",
            expr.span,
        )),
        ExprKind::Error => Err(CodegenError::semantic_inconsistency(
            "cannot generate code for parser error expression",
            expr.span,
        )),
    }
}

/// Emits LLVM IR for `expr` in statement position and discards any resulting value.
pub(crate) fn emit_expr_discard(
    ctx: &mut CodegenCtx<'_, '_>,
    expr: &Expr,
) -> Result<(), CodegenError> {
    match &expr.kind {
        ExprKind::Parenthesized(inner) => emit_expr_discard(ctx, inner),
        ExprKind::Sequence(exprs) => {
            for e in exprs {
                if ctx.current_block_terminated() {
                    break;
                }
                emit_expr_discard(ctx, e)?;
            }
            Ok(())
        }
        ExprKind::Literal(lit) if matches!(lit.kind, LiteralKind::Unit) => Ok(()),
        ExprKind::Call {
            callee,
            type_arguments,
            args,
        } => {
            let _ = emit_call(ctx, expr, callee, type_arguments.as_deref(), args)?;
            Ok(())
        }
        _ => {
            let _ = emit_rvalue(ctx, expr)?;
            Ok(())
        }
    }
}

/// Resolves an assignable L-value expression to `(address, llvm_elem_ty, canonical_elem_ty)`.
pub(crate) fn emit_lvalue<'ctx>(
    ctx: &mut CodegenCtx<'ctx, '_>,
    expr: &Expr,
) -> Result<(PointerValue<'ctx>, BasicTypeEnum<'ctx>, TyId), CodegenError> {
    match &expr.kind {
        ExprKind::Parenthesized(inner) => emit_lvalue(ctx, inner),
        ExprKind::Ident(ident) => {
            let sym_id = match ctx.resolve_node_resolution(expr.id, expr.span)? {
                Resolution::Symbol(id) => id,
                _ => {
                    return Err(CodegenError::semantic_inconsistency(
                        format!("identifier `{}` does not resolve to a variable symbol", ident.as_str()),
                        expr.span,
                    ));
                }
            };
            let sym_ty = ctx.resolve_symbol_type(sym_id, expr.span)?;
            let canon_ty = ctx.canonical_ty(sym_ty, expr.span)?;
            if let Some(slot) = ctx.locals.get(&sym_id).copied() {
                return Ok((slot.ptr, slot.ty, canon_ty));
            }
            if let Some(slot) = ctx.globals.get(&sym_id).copied() {
                return Ok((slot.global.as_pointer_value(), slot.ty, canon_ty));
            }
            Err(CodegenError::semantic_inconsistency(
                format!(
                    "variable `{}` has no allocated local or global slot",
                    ident.as_str()
                ),
                expr.span,
            ))
        }
        ExprKind::UnaryPrefix {
            op: PrefixUnaryOp::Deref,
            target,
        } => {
            let ptr_val = emit_rvalue(ctx, target)?.into_pointer_value();
            let raw_ptr_ty = ctx.resolve_node_type(target.id, target.span)?;
            let canon_ptr_ty = ctx.canonical_ty(raw_ptr_ty, target.span)?;
            let elem_ty = match ctx.model.types.get(canon_ptr_ty) {
                Ty::Pointer { elem, .. } | Ty::Reference { elem, .. } => *elem,
                _ => {
                    return Err(CodegenError::semantic_inconsistency(
                        "dereference target does not have a pointer or reference type",
                        target.span,
                    ));
                }
            };
            let canon_elem = ctx.canonical_ty(elem_ty, expr.span)?;
            let elem_llvm_ty = ctx.types.lower_basic_type(canon_elem, expr.span)?;
            Ok((ptr_val, elem_llvm_ty, canon_elem))
        }
        ExprKind::Member { .. } => Err(CodegenError::unsupported(
            "`struct` member lvalues are not yet implemented (scheduled for Phase 4)",
            expr.span,
        )),
        ExprKind::Index { .. } => Err(CodegenError::unsupported(
            "indexed lvalues are not supported in codegen MVP",
            expr.span,
        )),
        _ => Err(CodegenError::ir_generation(
            "expression cannot be used as an lvalue",
            expr.span,
        )),
    }
}

/// Emits a negated integer or float constant for `-N` literal expressions.
fn emit_negated_integer_literal<'ctx>(
    ctx: &mut CodegenCtx<'ctx, '_>,
    expr: &Expr,
    raw_magnitude: u64,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    let raw_ty = ctx.resolve_node_type(expr.id, expr.span)?;
    let canon_ty = ctx.canonical_ty(raw_ty, expr.span)?;
    match ctx.model.types.get(canon_ty) {
        Ty::Primitive(prim) if prim.is_integer() => {
            let int_ty = ctx.types.lower_basic_type(canon_ty, expr.span)?.into_int_type();
            Ok(int_ty
                .const_int(raw_magnitude.wrapping_neg(), true)
                .into())
        }
        Ty::Primitive(prim) if prim.is_float() => {
            let float_ty = ctx
                .types
                .lower_basic_type(canon_ty, expr.span)?
                .into_float_type();
            Ok(float_ty.const_float(-(raw_magnitude as f64)).into())
        }
        _ => Err(CodegenError::semantic_inconsistency(
            "unexpected semantic type for negated integer literal",
            expr.span,
        )),
    }
}

/// Emits an LLVM constant for a literal AST node.
fn emit_literal<'ctx>(
    ctx: &mut CodegenCtx<'ctx, '_>,
    expr: &Expr,
    kind: &LiteralKind,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    match kind {
        LiteralKind::Integer(int_lit) => {
            let raw_ty = ctx.resolve_node_type(expr.id, expr.span)?;
            let canon_ty = ctx.canonical_ty(raw_ty, expr.span)?;
            match ctx.model.types.get(canon_ty) {
                Ty::Primitive(prim) if prim.is_integer() => {
                    let int_ty = ctx.types.lower_basic_type(canon_ty, expr.span)?.into_int_type();
                    Ok(int_ty.const_int(int_lit.value, false).into())
                }
                Ty::Primitive(prim) if prim.is_float() => {
                    let float_ty = ctx
                        .types
                        .lower_basic_type(canon_ty, expr.span)?
                        .into_float_type();
                    Ok(float_ty.const_float(int_lit.value as f64).into())
                }
                _ => Err(CodegenError::semantic_inconsistency(
                    "integer literal resolved to non-numeric semantic type",
                    expr.span,
                )),
            }
        }
        LiteralKind::Float(float_lit) => {
            let raw_ty = ctx.resolve_node_type(expr.id, expr.span)?;
            let canon_ty = ctx.canonical_ty(raw_ty, expr.span)?;
            match ctx.model.types.get(canon_ty) {
                Ty::Primitive(prim) if prim.is_float() => {
                    let float_ty = ctx
                        .types
                        .lower_basic_type(canon_ty, expr.span)?
                        .into_float_type();
                    Ok(float_ty.const_float(float_lit.value).into())
                }
                _ => Err(CodegenError::semantic_inconsistency(
                    "float literal resolved to non-float semantic type",
                    expr.span,
                )),
            }
        }
        LiteralKind::Bool(val) => Ok(ctx.context.bool_type().const_int(u64::from(*val), false).into()),
        LiteralKind::Char(ch) => Ok(ctx
            .context
            .i32_type()
            .const_int(ch.value as u64, false)
            .into()),
        LiteralKind::Null => {
            let raw_ty = ctx.resolve_node_type(expr.id, expr.span)?;
            let canon_ty = ctx.canonical_ty(raw_ty, expr.span)?;
            match ctx.model.types.get(canon_ty) {
                Ty::Pointer { .. } | Ty::Primitive(PrimitiveTy::Rawptr) => Ok(ctx
                    .context
                    .ptr_type(AddressSpace::default())
                    .const_null()
                    .into()),
                _ => Err(CodegenError::unsupported(
                    "`null` for non-pointer `Option<T>` types is not supported in codegen MVP",
                    expr.span,
                )),
            }
        }
        LiteralKind::Unit => Err(CodegenError::semantic_inconsistency(
            "`()` unit literal cannot be used as a value",
            expr.span,
        )),
        LiteralKind::String(_) | LiteralKind::CString(_) | LiteralKind::BigInt(_) => {
            Err(CodegenError::unsupported(
                "string and bigint literals are not supported in codegen MVP",
                expr.span,
            ))
        }
    }
}

/// Loads the value of a variable identifier from its local or global LLVM slot.
fn emit_ident_load<'ctx>(
    ctx: &mut CodegenCtx<'ctx, '_>,
    expr: &Expr,
    name: &str,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    let sym_id = match ctx.resolve_node_resolution(expr.id, expr.span)? {
        Resolution::Symbol(id) => id,
        Resolution::EnumVariant(_) => {
            return Err(CodegenError::unsupported(
                "`enum` values are not supported in codegen MVP",
                expr.span,
            ));
        }
        _ => {
            return Err(CodegenError::semantic_inconsistency(
                format!("unexpected resolution for identifier `{name}`"),
                expr.span,
            ));
        }
    };

    if let Some(slot) = ctx.locals.get(&sym_id).copied() {
        return ctx
            .builder
            .build_load(slot.ty, slot.ptr, name)
            .map_err(|err| {
                CodegenError::ir_generation(
                    format!("failed to load local variable `{name}`: {err}"),
                    expr.span,
                )
            });
    }
    if let Some(slot) = ctx.globals.get(&sym_id).copied() {
        return ctx
            .builder
            .build_load(slot.ty, slot.global.as_pointer_value(), name)
            .map_err(|err| {
                CodegenError::ir_generation(
                    format!("failed to load global variable `{name}`: {err}"),
                    expr.span,
                )
            });
    }

    if matches!(
        ctx.model.symbols.get(sym_id).kind,
        SymbolKind::Function { .. }
    ) {
        return Err(CodegenError::unsupported(
            "first-class function values are not supported in codegen MVP",
            expr.span,
        ));
    }

    Err(CodegenError::semantic_inconsistency(
        format!("identifier `{name}` has no allocated storage slot"),
        expr.span,
    ))
}

/// Emits LLVM IR for prefix unary operators.
fn emit_unary_prefix<'ctx>(
    ctx: &mut CodegenCtx<'ctx, '_>,
    expr: &Expr,
    op: PrefixUnaryOp,
    target: &Expr,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    match op {
        PrefixUnaryOp::Plus => emit_rvalue(ctx, target),
        PrefixUnaryOp::Minus => {
            let val = emit_rvalue(ctx, target)?;
            let canon_ty = ctx.canonical_ty(ctx.resolve_node_type(expr.id, expr.span)?, expr.span)?;
            match ctx.model.types.get(canon_ty) {
                Ty::Primitive(prim) if prim.is_integer() => ctx
                    .builder
                    .build_int_neg(val.into_int_value(), "neg")
                    .map(Into::into)
                    .map_err(|err| {
                        CodegenError::ir_generation(
                            format!("failed to emit integer negation: {err}"),
                            expr.span,
                        )
                    }),
                Ty::Primitive(prim) if prim.is_float() => ctx
                    .builder
                    .build_float_neg(val.into_float_value(), "fneg")
                    .map(Into::into)
                    .map_err(|err| {
                        CodegenError::ir_generation(
                            format!("failed to emit float negation: {err}"),
                            expr.span,
                        )
                    }),
                _ => Err(CodegenError::semantic_inconsistency(
                    "unary `-` requires a numeric semantic type",
                    expr.span,
                )),
            }
        }
        PrefixUnaryOp::Not => {
            let val = emit_rvalue(ctx, target)?.into_int_value();
            ctx.builder
                .build_not(val, "lnot")
                .map(Into::into)
                .map_err(|err| {
                    CodegenError::ir_generation(
                        format!("failed to emit logical `!`: {err}"),
                        expr.span,
                    )
                })
        }
        PrefixUnaryOp::BitNot => {
            let val = emit_rvalue(ctx, target)?.into_int_value();
            ctx.builder
                .build_not(val, "bnot")
                .map(Into::into)
                .map_err(|err| {
                    CodegenError::ir_generation(
                        format!("failed to emit bitwise `~`: {err}"),
                        expr.span,
                    )
                })
        }
        PrefixUnaryOp::PreInc => emit_inc_dec(ctx, target, true, true, expr.span),
        PrefixUnaryOp::PreDec => emit_inc_dec(ctx, target, false, true, expr.span),
        PrefixUnaryOp::AddressOf => {
            let (ptr, _, _) = emit_lvalue(ctx, target)?;
            Ok(ptr.into())
        }
        PrefixUnaryOp::Deref => {
            let (ptr, elem_ty, _) = emit_lvalue(ctx, expr)?;
            ctx.builder
                .build_load(elem_ty, ptr, "deref")
                .map_err(|err| {
                    CodegenError::ir_generation(
                        format!("failed to dereference pointer: {err}"),
                        expr.span,
                    )
                })
        }
        PrefixUnaryOp::Try
        | PrefixUnaryOp::Await
        | PrefixUnaryOp::Spawn
        | PrefixUnaryOp::Delete
        | PrefixUnaryOp::Typeof => Err(CodegenError::unsupported(
            format!("unary `{op}` operator is not supported in codegen MVP"),
            expr.span,
        )),
    }
}

/// Emits LLVM IR for postfix unary operators.
fn emit_unary_postfix<'ctx>(
    ctx: &mut CodegenCtx<'ctx, '_>,
    expr: &Expr,
    op: PostfixUnaryOp,
    target: &Expr,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    match op {
        PostfixUnaryOp::PostInc => emit_inc_dec(ctx, target, true, false, expr.span),
        PostfixUnaryOp::PostDec => emit_inc_dec(ctx, target, false, false, expr.span),
        PostfixUnaryOp::NonNull => Err(CodegenError::unsupported(
            "postfix `!` operator is not supported in codegen MVP",
            expr.span,
        )),
    }
}

/// Emits prefix/postfix increment or decrement while evaluating the target lvalue exactly once.
fn emit_inc_dec<'ctx>(
    ctx: &mut CodegenCtx<'ctx, '_>,
    target: &Expr,
    is_inc: bool,
    is_prefix: bool,
    span: Span,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    let (ptr, elem_llvm_ty, elem_ty_id) = emit_lvalue(ctx, target)?;
    let old_val = ctx
        .builder
        .build_load(elem_llvm_ty, ptr, "incdec_old")
        .map_err(|err| {
            CodegenError::ir_generation(
                format!("failed to load target for inc/dec: {err}"),
                span,
            )
        })?;

    let new_val: BasicValueEnum<'ctx> = match ctx.model.types.get(elem_ty_id) {
        Ty::Primitive(prim) if prim.is_integer() => {
            let int_ty = elem_llvm_ty.into_int_type();
            let one = int_ty.const_int(1, false);
            let old_int = old_val.into_int_value();
            if is_inc {
                ctx.builder.build_int_add(old_int, one, "inc")
            } else {
                ctx.builder.build_int_sub(old_int, one, "dec")
            }
            .map(Into::into)
            .map_err(|err| {
                CodegenError::ir_generation(
                    format!("failed to emit integer inc/dec: {err}"),
                    span,
                )
            })?
        }
        Ty::Primitive(prim) if prim.is_float() => {
            let float_ty = elem_llvm_ty.into_float_type();
            let one = float_ty.const_float(1.0);
            let old_flt = old_val.into_float_value();
            if is_inc {
                ctx.builder.build_float_add(old_flt, one, "finc")
            } else {
                ctx.builder.build_float_sub(old_flt, one, "fdec")
            }
            .map(Into::into)
            .map_err(|err| {
                CodegenError::ir_generation(
                    format!("failed to emit float inc/dec: {err}"),
                    span,
                )
            })?
        }
        _ => {
            return Err(CodegenError::semantic_inconsistency(
                "increment/decrement target must have a numeric semantic type",
                span,
            ));
        }
    };

    ctx.builder.build_store(ptr, new_val).map_err(|err| {
        CodegenError::ir_generation(
            format!("failed to store updated inc/dec value: {err}"),
            span,
        )
    })?;

    Ok(if is_prefix { new_val } else { old_val })
}

/// Emits LLVM IR for binary expressions (excluding short-circuit `&&`/`||` scheduled for Phase 3).
fn emit_binary<'ctx>(
    ctx: &mut CodegenCtx<'ctx, '_>,
    expr: &Expr,
    op: BinaryOp,
    left: &Expr,
    right: &Expr,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    match op {
        BinaryOp::LogicalAnd | BinaryOp::LogicalOr => {
            return Err(CodegenError::unsupported(
                "short-circuit logical `&&`/`||` is not yet implemented (scheduled for Phase 3)",
                expr.span,
            ));
        }
        BinaryOp::NullCoalescing => {
            return Err(CodegenError::unsupported(
                "null-coalescing `??` is not supported in codegen MVP",
                expr.span,
            ));
        }
        _ => {}
    }

    let lhs_ty = ctx.canonical_ty(ctx.resolve_node_type(left.id, left.span)?, left.span)?;
    let rhs_ty = ctx.canonical_ty(ctx.resolve_node_type(right.id, right.span)?, right.span)?;
    let lhs_val = emit_rvalue(ctx, left)?;
    let rhs_val = emit_rvalue(ctx, right)?;
    emit_binary_op(ctx, op, lhs_ty, lhs_val, rhs_ty, rhs_val, expr.span)
}

/// Emits an assignment or compound assignment expression, evaluating the lvalue address once.
fn emit_assign<'ctx>(
    ctx: &mut CodegenCtx<'ctx, '_>,
    expr: &Expr,
    op: AssignOp,
    target: &Expr,
    value: &Expr,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    match op {
        AssignOp::LogicalAndAssign | AssignOp::LogicalOrAssign => {
            return Err(CodegenError::unsupported(
                "logical compound assignment `&&=`/`||=` is not yet implemented (scheduled for Phase 3)",
                expr.span,
            ));
        }
        AssignOp::NullCoalescingAssign => {
            return Err(CodegenError::unsupported(
                "null-coalescing assignment `??=` is not supported in codegen MVP",
                expr.span,
            ));
        }
        _ => {}
    }

    let (ptr, elem_llvm_ty, lhs_ty) = emit_lvalue(ctx, target)?;

    let stored_val = if let Some(bin_op) = op.to_binary_op() {
        let lhs_val = ctx
            .builder
            .build_load(elem_llvm_ty, ptr, "assign_lhs")
            .map_err(|err| {
                CodegenError::ir_generation(
                    format!("failed to load lhs for compound assignment: {err}"),
                    expr.span,
                )
            })?;
        let rhs_ty = ctx.canonical_ty(ctx.resolve_node_type(value.id, value.span)?, value.span)?;
        let rhs_val = emit_rvalue(ctx, value)?;
        emit_binary_op(ctx, bin_op, lhs_ty, lhs_val, rhs_ty, rhs_val, expr.span)?
    } else {
        emit_rvalue(ctx, value)?
    };

    ctx.builder.build_store(ptr, stored_val).map_err(|err| {
        CodegenError::ir_generation(
            format!("failed to store assigned value: {err}"),
            expr.span,
        )
    })?;

    Ok(stored_val)
}

/// Dispatches arithmetic, bitwise, shift, exponentiation, and comparison operations on lowered values.
fn emit_binary_op<'ctx>(
    ctx: &mut CodegenCtx<'ctx, '_>,
    op: BinaryOp,
    lhs_ty: TyId,
    lhs_val: BasicValueEnum<'ctx>,
    _rhs_ty: TyId,
    rhs_val: BasicValueEnum<'ctx>,
    span: Span,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    match op {
        BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul | BinaryOp::Div | BinaryOp::Rem => {
            emit_arith_op(ctx, op, lhs_ty, lhs_val, rhs_val, span)
        }
        BinaryOp::Pow => emit_pow_op(ctx, lhs_ty, lhs_val, rhs_val, span),
        BinaryOp::BitAnd | BinaryOp::BitOr | BinaryOp::BitXor => {
            emit_bitwise_op(ctx, op, lhs_val.into_int_value(), rhs_val.into_int_value(), span)
        }
        BinaryOp::Shl | BinaryOp::Shr | BinaryOp::Ushr => emit_shift_op(
            ctx,
            op,
            lhs_ty,
            lhs_val.into_int_value(),
            rhs_val.into_int_value(),
            span,
        ),
        BinaryOp::Lt
        | BinaryOp::Le
        | BinaryOp::Gt
        | BinaryOp::Ge
        | BinaryOp::Eq
        | BinaryOp::Ne => emit_cmp_op(ctx, op, lhs_ty, lhs_val, rhs_val, span),
        BinaryOp::LogicalAnd | BinaryOp::LogicalOr | BinaryOp::NullCoalescing => {
            Err(CodegenError::unsupported(
                format!("binary operator `{op}` is not supported in Phase 2"),
                span,
            ))
        }
    }
}

/// Emits signed/unsigned integer or floating-point `+`, `-`, `*`, `/`, `%`.
fn emit_arith_op<'ctx>(
    ctx: &mut CodegenCtx<'ctx, '_>,
    op: BinaryOp,
    operand_ty: TyId,
    lhs_val: BasicValueEnum<'ctx>,
    rhs_val: BasicValueEnum<'ctx>,
    span: Span,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    match ctx.model.types.get(operand_ty) {
        Ty::Primitive(prim) if prim.is_integer() => {
            let l = lhs_val.into_int_value();
            let r = rhs_val.into_int_value();
            let res = match op {
                BinaryOp::Add => ctx.builder.build_int_add(l, r, "add"),
                BinaryOp::Sub => ctx.builder.build_int_sub(l, r, "sub"),
                BinaryOp::Mul => ctx.builder.build_int_mul(l, r, "mul"),
                BinaryOp::Div if prim.is_signed_int() => {
                    ctx.builder.build_int_signed_div(l, r, "sdiv")
                }
                BinaryOp::Div => ctx.builder.build_int_unsigned_div(l, r, "udiv"),
                BinaryOp::Rem if prim.is_signed_int() => {
                    ctx.builder.build_int_signed_rem(l, r, "srem")
                }
                BinaryOp::Rem => ctx.builder.build_int_unsigned_rem(l, r, "urem"),
                _ => unreachable!("non-arithmetic op passed to emit_arith_op"),
            };
            res.map(Into::into).map_err(|err| {
                CodegenError::ir_generation(
                    format!("failed to emit integer `{op}`: {err}"),
                    span,
                )
            })
        }
        Ty::Primitive(prim) if prim.is_float() => {
            let l = lhs_val.into_float_value();
            let r = rhs_val.into_float_value();
            let res = match op {
                BinaryOp::Add => ctx.builder.build_float_add(l, r, "fadd"),
                BinaryOp::Sub => ctx.builder.build_float_sub(l, r, "fsub"),
                BinaryOp::Mul => ctx.builder.build_float_mul(l, r, "fmul"),
                BinaryOp::Div => ctx.builder.build_float_div(l, r, "fdiv"),
                BinaryOp::Rem => ctx.builder.build_float_rem(l, r, "frem"),
                _ => unreachable!("non-arithmetic op passed to emit_arith_op"),
            };
            res.map(Into::into).map_err(|err| {
                CodegenError::ir_generation(
                    format!("failed to emit float `{op}`: {err}"),
                    span,
                )
            })
        }
        Ty::Primitive(PrimitiveTy::String) => Err(CodegenError::unsupported(
            "`string` concatenation is not supported in codegen MVP",
            span,
        )),
        _ => Err(CodegenError::semantic_inconsistency(
            format!("invalid operand type for `{op}`"),
            span,
        )),
    }
}

/// Emits `**` exponentiation via `llvm.pow` for floats or an internal squaring helper for integers.
fn emit_pow_op<'ctx>(
    ctx: &mut CodegenCtx<'ctx, '_>,
    operand_ty: TyId,
    lhs_val: BasicValueEnum<'ctx>,
    rhs_val: BasicValueEnum<'ctx>,
    span: Span,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    match ctx.model.types.get(operand_ty).clone() {
        Ty::Primitive(prim) if prim.is_float() => {
            let float_ty = lhs_val.into_float_value().get_type();
            let intrinsic = Intrinsic::find("llvm.pow").ok_or_else(|| {
                CodegenError::ir_generation("failed to locate `llvm.pow` intrinsic", span)
            })?;
            let pow_fn = intrinsic
                .get_declaration(&ctx.module, &[float_ty.into()])
                .ok_or_else(|| {
                    CodegenError::ir_generation(
                        "failed to declare `llvm.pow` intrinsic for float type",
                        span,
                    )
                })?;
            let call = ctx
                .builder
                .build_call(pow_fn, &[lhs_val.into(), rhs_val.into()], "fpow")
                .map_err(|err| {
                    CodegenError::ir_generation(
                        format!("failed to emit `llvm.pow` call: {err}"),
                        span,
                    )
                })?;
            call.try_as_basic_value().basic().ok_or_else(|| {
                CodegenError::ir_generation("expected return value from `llvm.pow`", span)
            })
        }
        Ty::Primitive(prim) if prim.is_integer() => {
            let int_ty = lhs_val.into_int_value().get_type();
            let bits = int_ty.get_bit_width();
            let is_signed = prim.is_signed_int();
            let helper = get_or_emit_int_pow_helper(ctx, int_ty, bits, is_signed, span)?;
            let call = ctx
                .builder
                .build_call(helper, &[lhs_val.into(), rhs_val.into()], "ipow")
                .map_err(|err| {
                    CodegenError::ir_generation(
                        format!("failed to emit integer pow helper call: {err}"),
                        span,
                    )
                })?;
            call.try_as_basic_value().basic().ok_or_else(|| {
                CodegenError::ir_generation("expected return value from integer pow helper", span)
            })
        }
        _ => Err(CodegenError::semantic_inconsistency(
            "exponentiation `**` requires numeric operands",
            span,
        )),
    }
}

/// Returns a cached or newly generated internal helper (`__ky_pow_{i|u}{bits}`) for integer `**`.
///
/// LLVM IR has no built-in integer exponentiation instruction, so this emits a self-contained
/// exponentiation-by-squaring loop with `Internal` linkage (avoiding any `libm` dependency).
/// Edge cases follow Kyanos integer semantics: `0 ** 0 == 1`, and negative exponents on signed
/// integers return `0` (truncating toward zero like integer division). The active builder insert
/// block is saved and restored so mid-expression helper emission does not disturb the caller.
fn get_or_emit_int_pow_helper<'ctx>(
    ctx: &mut CodegenCtx<'ctx, '_>,
    int_ty: IntType<'ctx>,
    bits: u32,
    is_signed: bool,
    span: Span,
) -> Result<FunctionValue<'ctx>, CodegenError> {
    let key = (bits, is_signed);
    if let Some(&existing) = ctx.pow_helpers.get(&key) {
        return Ok(existing);
    }

    // Preserve the caller's builder position before emitting a separate helper function body.
    let saved_bb = ctx.builder.get_insert_block();
    let fn_name = format!("__ky_pow_{}{}", if is_signed { 'i' } else { 'u' }, bits);
    let fn_ty = int_ty.fn_type(&[int_ty.into(), int_ty.into()], false);
    let fn_val = ctx.module.add_function(&fn_name, fn_ty, Some(Linkage::Internal));

    let entry_bb = ctx.context.append_basic_block(fn_val, "entry");
    let loop_cond_bb = ctx.context.append_basic_block(fn_val, "loop_cond");
    let loop_body_bb = ctx.context.append_basic_block(fn_val, "loop_body");
    let mul_res_bb = ctx.context.append_basic_block(fn_val, "mul_res");
    let step_bb = ctx.context.append_basic_block(fn_val, "step");
    let exit_bb = ctx.context.append_basic_block(fn_val, "exit");

    let build_res = (|| -> Result<(), CodegenError> {
        let base_arg = fn_val
            .get_nth_param(0)
            .ok_or_else(|| CodegenError::ir_generation("missing pow base param", span))?
            .into_int_value();
        let exp_arg = fn_val
            .get_nth_param(1)
            .ok_or_else(|| CodegenError::ir_generation("missing pow exp param", span))?
            .into_int_value();

        let zero = int_ty.const_int(0, false);
        let one = int_ty.const_int(1, false);

        ctx.builder.position_at_end(entry_bb);
        // Initialize `res = 1` in entry allocas so `exp == 0` (including `0 ** 0`) yields `1`.
        let res_ptr = ctx
            .builder
            .build_alloca(int_ty, "res")
            .map_err(|err| CodegenError::ir_generation(format!("pow alloca failed: {err}"), span))?;
        let base_ptr = ctx
            .builder
            .build_alloca(int_ty, "b")
            .map_err(|err| CodegenError::ir_generation(format!("pow alloca failed: {err}"), span))?;
        let exp_ptr = ctx
            .builder
            .build_alloca(int_ty, "e")
            .map_err(|err| CodegenError::ir_generation(format!("pow alloca failed: {err}"), span))?;

        ctx.builder
            .build_store(res_ptr, one)
            .map_err(|err| CodegenError::ir_generation(format!("pow store failed: {err}"), span))?;
        ctx.builder
            .build_store(base_ptr, base_arg)
            .map_err(|err| CodegenError::ir_generation(format!("pow store failed: {err}"), span))?;
        ctx.builder
            .build_store(exp_ptr, exp_arg)
            .map_err(|err| CodegenError::ir_generation(format!("pow store failed: {err}"), span))?;

        if is_signed {
            // Return `0` immediately for negative signed exponents (matching integer truncation).
            let neg_ret_bb = ctx.context.append_basic_block(fn_val, "neg_ret");
            let is_neg = ctx
                .builder
                .build_int_compare(IntPredicate::SLT, exp_arg, zero, "is_neg_exp")
                .map_err(|err| {
                    CodegenError::ir_generation(format!("pow icmp failed: {err}"), span)
                })?;
            ctx.builder
                .build_conditional_branch(is_neg, neg_ret_bb, loop_cond_bb)
                .map_err(|err| {
                    CodegenError::ir_generation(format!("pow br failed: {err}"), span)
                })?;

            ctx.builder.position_at_end(neg_ret_bb);
            ctx.builder
                .build_return(Some(&zero))
                .map_err(|err| CodegenError::ir_generation(format!("pow ret failed: {err}"), span))?;
        } else {
            ctx.builder
                .build_unconditional_branch(loop_cond_bb)
                .map_err(|err| CodegenError::ir_generation(format!("pow br failed: {err}"), span))?;
        }

        // Loop condition: continue while remaining exponent bits are non-zero (`e != 0`).
        ctx.builder.position_at_end(loop_cond_bb);
        let cur_exp = ctx
            .builder
            .build_load(int_ty, exp_ptr, "cur_e")
            .map_err(|err| CodegenError::ir_generation(format!("pow load failed: {err}"), span))?
            .into_int_value();
        let has_exp = ctx
            .builder
            .build_int_compare(IntPredicate::NE, cur_exp, zero, "has_e")
            .map_err(|err| CodegenError::ir_generation(format!("pow icmp failed: {err}"), span))?;
        ctx.builder
            .build_conditional_branch(has_exp, loop_body_bb, exit_bb)
            .map_err(|err| CodegenError::ir_generation(format!("pow br failed: {err}"), span))?;

        // Loop body: multiply `res` by `b` when the least-significant bit of `e` is set (`e & 1 != 0`).
        ctx.builder.position_at_end(loop_body_bb);
        let e_val = ctx
            .builder
            .build_load(int_ty, exp_ptr, "e_val")
            .map_err(|err| CodegenError::ir_generation(format!("pow load failed: {err}"), span))?
            .into_int_value();
        let lsb = ctx
            .builder
            .build_and(e_val, one, "lsb")
            .map_err(|err| CodegenError::ir_generation(format!("pow and failed: {err}"), span))?;
        let is_odd = ctx
            .builder
            .build_int_compare(IntPredicate::NE, lsb, zero, "is_odd")
            .map_err(|err| CodegenError::ir_generation(format!("pow icmp failed: {err}"), span))?;
        ctx.builder
            .build_conditional_branch(is_odd, mul_res_bb, step_bb)
            .map_err(|err| CodegenError::ir_generation(format!("pow br failed: {err}"), span))?;

        ctx.builder.position_at_end(mul_res_bb);
        let cur_res = ctx
            .builder
            .build_load(int_ty, res_ptr, "cur_r")
            .map_err(|err| CodegenError::ir_generation(format!("pow load failed: {err}"), span))?
            .into_int_value();
        let cur_b = ctx
            .builder
            .build_load(int_ty, base_ptr, "cur_b")
            .map_err(|err| CodegenError::ir_generation(format!("pow load failed: {err}"), span))?
            .into_int_value();
        let next_res = ctx
            .builder
            .build_int_mul(cur_res, cur_b, "next_r")
            .map_err(|err| CodegenError::ir_generation(format!("pow mul failed: {err}"), span))?;
        ctx.builder
            .build_store(res_ptr, next_res)
            .map_err(|err| CodegenError::ir_generation(format!("pow store failed: {err}"), span))?;
        ctx.builder
            .build_unconditional_branch(step_bb)
            .map_err(|err| CodegenError::ir_generation(format!("pow br failed: {err}"), span))?;

        // Step block: square `b` and shift `e` right logically (`e >>>= 1`) for the next bit.
        ctx.builder.position_at_end(step_bb);
        let step_b = ctx
            .builder
            .build_load(int_ty, base_ptr, "step_b")
            .map_err(|err| CodegenError::ir_generation(format!("pow load failed: {err}"), span))?
            .into_int_value();
        let next_b = ctx
            .builder
            .build_int_mul(step_b, step_b, "next_b")
            .map_err(|err| CodegenError::ir_generation(format!("pow mul failed: {err}"), span))?;
        ctx.builder
            .build_store(base_ptr, next_b)
            .map_err(|err| CodegenError::ir_generation(format!("pow store failed: {err}"), span))?;
        let step_e = ctx
            .builder
            .build_load(int_ty, exp_ptr, "step_e")
            .map_err(|err| CodegenError::ir_generation(format!("pow load failed: {err}"), span))?
            .into_int_value();
        let next_e = ctx
            .builder
            .build_right_shift(step_e, one, false, "next_e")
            .map_err(|err| CodegenError::ir_generation(format!("pow shr failed: {err}"), span))?;
        ctx.builder
            .build_store(exp_ptr, next_e)
            .map_err(|err| CodegenError::ir_generation(format!("pow store failed: {err}"), span))?;
        ctx.builder
            .build_unconditional_branch(loop_cond_bb)
            .map_err(|err| CodegenError::ir_generation(format!("pow br failed: {err}"), span))?;

        ctx.builder.position_at_end(exit_bb);
        let final_res = ctx
            .builder
            .build_load(int_ty, res_ptr, "final_r")
            .map_err(|err| CodegenError::ir_generation(format!("pow load failed: {err}"), span))?;
        ctx.builder
            .build_return(Some(&final_res))
            .map_err(|err| CodegenError::ir_generation(format!("pow ret failed: {err}"), span))?;
        Ok(())
    })();

    if let Some(bb) = saved_bb {
        ctx.builder.position_at_end(bb);
    }

    build_res?;
    ctx.pow_helpers.insert(key, fn_val);
    Ok(fn_val)
}

/// Emits bitwise `&`, `|`, `^` on integer values.
fn emit_bitwise_op<'ctx>(
    ctx: &CodegenCtx<'ctx, '_>,
    op: BinaryOp,
    lhs: IntValue<'ctx>,
    rhs: IntValue<'ctx>,
    span: Span,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    let res = match op {
        BinaryOp::BitAnd => ctx.builder.build_and(lhs, rhs, "and"),
        BinaryOp::BitOr => ctx.builder.build_or(lhs, rhs, "or"),
        BinaryOp::BitXor => ctx.builder.build_xor(lhs, rhs, "xor"),
        _ => unreachable!("non-bitwise op passed to emit_bitwise_op"),
    };
    res.map(Into::into).map_err(|err| {
        CodegenError::ir_generation(format!("failed to emit `{op}`: {err}"), span)
    })
}

/// Emits wrapping bit-shifts (`<<`, `>>`, `>>>`) by width-matching and masking the shift amount.
fn emit_shift_op<'ctx>(
    ctx: &CodegenCtx<'ctx, '_>,
    op: BinaryOp,
    lhs_ty: TyId,
    lhs: IntValue<'ctx>,
    rhs: IntValue<'ctx>,
    span: Span,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    let is_lhs_signed = matches!(
        ctx.model.types.get(lhs_ty),
        Ty::Primitive(prim) if prim.is_signed_int()
    );
    let lhs_int_ty = lhs.get_type();
    let lhs_bits = lhs_int_ty.get_bit_width();
    let rhs_bits = rhs.get_type().get_bit_width();

    let rhs_matched = if rhs_bits == lhs_bits {
        rhs
    } else if rhs_bits > lhs_bits {
        ctx.builder
            .build_int_truncate(rhs, lhs_int_ty, "sh_trunc")
            .map_err(|err| {
                CodegenError::ir_generation(format!("failed to truncate shift count: {err}"), span)
            })?
    } else {
        ctx.builder
            .build_int_z_extend(rhs, lhs_int_ty, "sh_zext")
            .map_err(|err| {
                CodegenError::ir_generation(format!("failed to extend shift count: {err}"), span)
            })?
    };

    let mask = lhs_int_ty.const_int((lhs_bits - 1) as u64, false);
    let masked_rhs = ctx
        .builder
        .build_and(rhs_matched, mask, "sh_mask")
        .map_err(|err| {
            CodegenError::ir_generation(format!("failed to mask shift count: {err}"), span)
        })?;

    let res = match op {
        BinaryOp::Shl => ctx.builder.build_left_shift(lhs, masked_rhs, "shl"),
        BinaryOp::Shr => ctx
            .builder
            .build_right_shift(lhs, masked_rhs, is_lhs_signed, "shr"),
        BinaryOp::Ushr => ctx.builder.build_right_shift(lhs, masked_rhs, false, "ushr"),
        _ => unreachable!("non-shift op passed to emit_shift_op"),
    };
    res.map(Into::into).map_err(|err| {
        CodegenError::ir_generation(format!("failed to emit `{op}`: {err}"), span)
    })
}

/// Emits relational and equality comparisons (`<`, `<=`, `>`, `>=`, `==`, `!=`) returning `i1`.
fn emit_cmp_op<'ctx>(
    ctx: &CodegenCtx<'ctx, '_>,
    op: BinaryOp,
    operand_ty: TyId,
    lhs_val: BasicValueEnum<'ctx>,
    rhs_val: BasicValueEnum<'ctx>,
    span: Span,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    match ctx.model.types.get(operand_ty) {
        Ty::Primitive(prim) if prim.is_integer() || *prim == PrimitiveTy::Char => {
            let signed = prim.is_signed_int();
            let pred = match op {
                BinaryOp::Eq => IntPredicate::EQ,
                BinaryOp::Ne => IntPredicate::NE,
                BinaryOp::Lt if signed => IntPredicate::SLT,
                BinaryOp::Lt => IntPredicate::ULT,
                BinaryOp::Le if signed => IntPredicate::SLE,
                BinaryOp::Le => IntPredicate::ULE,
                BinaryOp::Gt if signed => IntPredicate::SGT,
                BinaryOp::Gt => IntPredicate::UGT,
                BinaryOp::Ge if signed => IntPredicate::SGE,
                BinaryOp::Ge => IntPredicate::UGE,
                _ => unreachable!("non-cmp op passed to emit_cmp_op"),
            };
            ctx.builder
                .build_int_compare(
                    pred,
                    lhs_val.into_int_value(),
                    rhs_val.into_int_value(),
                    "icmp",
                )
                .map(Into::into)
                .map_err(|err| {
                    CodegenError::ir_generation(
                        format!("failed to emit integer comparison: {err}"),
                        span,
                    )
                })
        }
        Ty::Primitive(PrimitiveTy::Bool) => {
            let pred = match op {
                BinaryOp::Eq => IntPredicate::EQ,
                BinaryOp::Ne => IntPredicate::NE,
                _ => {
                    return Err(CodegenError::semantic_inconsistency(
                        format!("unsupported comparison `{op}` on `bool`"),
                        span,
                    ));
                }
            };
            ctx.builder
                .build_int_compare(
                    pred,
                    lhs_val.into_int_value(),
                    rhs_val.into_int_value(),
                    "bcmp",
                )
                .map(Into::into)
                .map_err(|err| {
                    CodegenError::ir_generation(
                        format!("failed to emit bool comparison: {err}"),
                        span,
                    )
                })
        }
        Ty::Primitive(prim) if prim.is_float() => {
            let pred = match op {
                BinaryOp::Eq => FloatPredicate::OEQ,
                BinaryOp::Ne => FloatPredicate::UNE,
                BinaryOp::Lt => FloatPredicate::OLT,
                BinaryOp::Le => FloatPredicate::OLE,
                BinaryOp::Gt => FloatPredicate::OGT,
                BinaryOp::Ge => FloatPredicate::OGE,
                _ => unreachable!("non-cmp op passed to emit_cmp_op"),
            };
            ctx.builder
                .build_float_compare(
                    pred,
                    lhs_val.into_float_value(),
                    rhs_val.into_float_value(),
                    "fcmp",
                )
                .map(Into::into)
                .map_err(|err| {
                    CodegenError::ir_generation(
                        format!("failed to emit float comparison: {err}"),
                        span,
                    )
                })
        }
        Ty::Pointer { .. } | Ty::Primitive(PrimitiveTy::Rawptr) => {
            let pred = match op {
                BinaryOp::Eq => IntPredicate::EQ,
                BinaryOp::Ne => IntPredicate::NE,
                _ => {
                    return Err(CodegenError::semantic_inconsistency(
                        format!("unsupported pointer comparison `{op}`"),
                        span,
                    ));
                }
            };
            let ptr_int_ty = ctx.pointer_int_type();
            let lhs_int = ctx
                .builder
                .build_ptr_to_int(lhs_val.into_pointer_value(), ptr_int_ty, "p2i_l")
                .map_err(|err| {
                    CodegenError::ir_generation(
                        format!("failed to convert lhs pointer for comparison: {err}"),
                        span,
                    )
                })?;
            let rhs_int = ctx
                .builder
                .build_ptr_to_int(rhs_val.into_pointer_value(), ptr_int_ty, "p2i_r")
                .map_err(|err| {
                    CodegenError::ir_generation(
                        format!("failed to convert rhs pointer for comparison: {err}"),
                        span,
                    )
                })?;
            ctx.builder
                .build_int_compare(pred, lhs_int, rhs_int, "pcmp")
                .map(Into::into)
                .map_err(|err| {
                    CodegenError::ir_generation(
                        format!("failed to emit pointer comparison: {err}"),
                        span,
                    )
                })
        }
        Ty::Named { symbol, .. }
            if matches!(ctx.model.symbols.get(*symbol).kind, SymbolKind::Struct { .. }) =>
        {
            Err(CodegenError::unsupported(
                "`struct` comparison is not yet implemented (scheduled for Phase 4)",
                span,
            ))
        }
        _ => Err(CodegenError::unsupported(
            format!("comparison `{op}` is not supported for this type in codegen MVP"),
            span,
        )),
    }
}

/// Emits explicit `expr as TargetType` casts across primitives, `char`, `bool`, and pointers.
fn emit_cast<'ctx>(
    ctx: &mut CodegenCtx<'ctx, '_>,
    expr: &Expr,
    inner: &Expr,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    let from_ty = ctx.canonical_ty(ctx.resolve_node_type(inner.id, inner.span)?, inner.span)?;
    let to_ty = ctx.canonical_ty(ctx.resolve_node_type(expr.id, expr.span)?, expr.span)?;
    let val = emit_rvalue(ctx, inner)?;

    if from_ty == to_ty {
        return Ok(val);
    }

    let target_llvm_ty = ctx.types.lower_basic_type(to_ty, expr.span)?;
    let from_kind = ctx.model.types.get(from_ty).clone();
    let to_kind = ctx.model.types.get(to_ty).clone();

    match (&from_kind, &to_kind) {
        // Integer <-> Integer
        (Ty::Primitive(a), Ty::Primitive(b)) if a.is_integer() && b.is_integer() => {
            emit_int_cast(
                ctx,
                val.into_int_value(),
                a.is_signed_int(),
                target_llvm_ty.into_int_type(),
                expr.span,
            )
        }
        // Integer -> Float
        (Ty::Primitive(a), Ty::Primitive(b)) if a.is_integer() && b.is_float() => {
            let flt_ty = target_llvm_ty.into_float_type();
            let res = if a.is_signed_int() {
                ctx.builder
                    .build_signed_int_to_float(val.into_int_value(), flt_ty, "sitofp")
            } else {
                ctx.builder
                    .build_unsigned_int_to_float(val.into_int_value(), flt_ty, "uitofp")
            };
            res.map(Into::into).map_err(|err| {
                CodegenError::ir_generation(format!("failed to emit int->float cast: {err}"), expr.span)
            })
        }
        // Float -> Integer
        (Ty::Primitive(a), Ty::Primitive(b)) if a.is_float() && b.is_integer() => {
            let int_ty = target_llvm_ty.into_int_type();
            let res = if b.is_signed_int() {
                ctx.builder
                    .build_float_to_signed_int(val.into_float_value(), int_ty, "fptosi")
            } else {
                ctx.builder
                    .build_float_to_unsigned_int(val.into_float_value(), int_ty, "fptoui")
            };
            res.map(Into::into).map_err(|err| {
                CodegenError::ir_generation(format!("failed to emit float->int cast: {err}"), expr.span)
            })
        }
        // Float <-> Float
        (Ty::Primitive(a), Ty::Primitive(b)) if a.is_float() && b.is_float() => {
            let src_flt = val.into_float_value();
            let dst_ty = target_llvm_ty.into_float_type();
            let res = match (a, b) {
                (PrimitiveTy::F32, PrimitiveTy::F64) => {
                    ctx.builder.build_float_ext(src_flt, dst_ty, "fpext")
                }
                (PrimitiveTy::F64, PrimitiveTy::F32) => {
                    ctx.builder.build_float_trunc(src_flt, dst_ty, "fptrunc")
                }
                _ => return Ok(val),
            };
            res.map(Into::into).map_err(|err| {
                CodegenError::ir_generation(
                    format!("failed to emit float->float cast: {err}"),
                    expr.span,
                )
            })
        }
        // Bool -> Integer
        (Ty::Primitive(PrimitiveTy::Bool), Ty::Primitive(b)) if b.is_integer() => ctx
            .builder
            .build_int_z_extend(
                val.into_int_value(),
                target_llvm_ty.into_int_type(),
                "bool2int",
            )
            .map(Into::into)
            .map_err(|err| {
                CodegenError::ir_generation(format!("failed to emit bool->int cast: {err}"), expr.span)
            }),
        // Char -> Integer (char is unsigned 32-bit scalar)
        (Ty::Primitive(PrimitiveTy::Char), Ty::Primitive(b)) if b.is_integer() => emit_int_cast(
            ctx,
            val.into_int_value(),
            false,
            target_llvm_ty.into_int_type(),
            expr.span,
        ),
        // Integer -> Char
        (Ty::Primitive(a), Ty::Primitive(PrimitiveTy::Char)) if a.is_integer() => emit_int_cast(
            ctx,
            val.into_int_value(),
            a.is_signed_int(),
            target_llvm_ty.into_int_type(),
            expr.span,
        ),
        // Pointer <-> Pointer (all pointers are opaque `ptr`)
        (
            Ty::Pointer { .. } | Ty::Primitive(PrimitiveTy::Rawptr),
            Ty::Pointer { .. } | Ty::Primitive(PrimitiveTy::Rawptr),
        ) => Ok(val),
        // isize / usize -> Pointer
        (
            Ty::Primitive(PrimitiveTy::Isize | PrimitiveTy::Usize),
            Ty::Pointer { .. } | Ty::Primitive(PrimitiveTy::Rawptr),
        ) => ctx
            .builder
            .build_int_to_ptr(
                val.into_int_value(),
                target_llvm_ty.into_pointer_type(),
                "i2p",
            )
            .map(Into::into)
            .map_err(|err| {
                CodegenError::ir_generation(format!("failed to emit int->ptr cast: {err}"), expr.span)
            }),
        // Pointer -> isize / usize
        (
            Ty::Pointer { .. } | Ty::Primitive(PrimitiveTy::Rawptr),
            Ty::Primitive(PrimitiveTy::Isize | PrimitiveTy::Usize),
        ) => ctx
            .builder
            .build_ptr_to_int(
                val.into_pointer_value(),
                target_llvm_ty.into_int_type(),
                "p2i",
            )
            .map(Into::into)
            .map_err(|err| {
                CodegenError::ir_generation(format!("failed to emit ptr->int cast: {err}"), expr.span)
            }),
        _ => Err(CodegenError::unsupported(
            "cast target or source type is not supported in codegen MVP",
            expr.span,
        )),
    }
}

/// Emits an integer resize (`trunc`, `sext`, `zext`, or no-op) to `dst_ty`.
fn emit_int_cast<'ctx>(
    ctx: &CodegenCtx<'ctx, '_>,
    src: IntValue<'ctx>,
    src_signed: bool,
    dst_ty: IntType<'ctx>,
    span: Span,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    let src_bits = src.get_type().get_bit_width();
    let dst_bits = dst_ty.get_bit_width();
    if src_bits == dst_bits {
        return Ok(src.into());
    }
    if src_bits > dst_bits {
        return ctx
            .builder
            .build_int_truncate(src, dst_ty, "itrunc")
            .map(Into::into)
            .map_err(|err| {
                CodegenError::ir_generation(format!("failed to emit integer trunc: {err}"), span)
            });
    }
    let res = if src_signed {
        ctx.builder.build_int_s_extend(src, dst_ty, "sext")
    } else {
        ctx.builder.build_int_z_extend(src, dst_ty, "zext")
    };
    res.map(Into::into).map_err(|err| {
        CodegenError::ir_generation(format!("failed to emit integer extend: {err}"), span)
    })
}

/// Computes `sizeof(Type)` or `sizeof(expr)` at compile time via LLVM `TargetData` without evaluating `expr`.
fn emit_sizeof<'ctx>(
    ctx: &mut CodegenCtx<'ctx, '_>,
    expr: &Expr,
    target: &SizeofTarget,
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    let target_ty = match target {
        SizeofTarget::Type(ast_ty) => match ctx.resolve_node_resolution(ast_ty.id, ast_ty.span)? {
            Resolution::Type(ty_id) => ty_id,
            Resolution::Primitive(prim) => ctx.model.types.primitive(prim),
            _ => {
                return Err(CodegenError::semantic_inconsistency(
                    "unexpected semantic resolution inside `sizeof(Type)`",
                    ast_ty.span,
                ));
            }
        },
        SizeofTarget::Expr(inner) => ctx.resolve_node_type(inner.id, inner.span)?,
    };

    let size_bytes = ctx.sizeof_ty(target_ty, expr.span)?;
    Ok(ctx
        .pointer_int_type()
        .const_int(size_bytes, false)
        .into())
}

/// Emits a direct top-level function call with left-to-right argument evaluation and default filling.
///
/// Phase 2 restricts calls to non-generic, non-spread, direct identifier callees (`E6001` otherwise).
/// When trailing arguments are omitted, default expressions are evaluated at the call site in
/// parameter order using temporary entry-block `alloca` bindings so earlier parameters (e.g.
/// `b = a * 2`) can be referenced safely without clobbering active recursive frames. Calls returning
/// `never` terminate the current block with `unreachable` and yield `None`.
fn emit_call<'ctx>(
    ctx: &mut CodegenCtx<'ctx, '_>,
    expr: &Expr,
    callee: &Expr,
    type_arguments: Option<&TypeArguments>,
    args: &[Argument],
) -> Result<Option<BasicValueEnum<'ctx>>, CodegenError> {
    if type_arguments.is_some() {
        return Err(CodegenError::unsupported(
            "generic function calls are not supported in codegen MVP",
            expr.span,
        ));
    }
    for arg in args {
        if arg.is_spread {
            return Err(CodegenError::unsupported(
                "spread call arguments are not supported in codegen MVP",
                arg.span,
            ));
        }
    }

    let ExprKind::Ident(callee_ident) = &callee.kind else {
        return Err(CodegenError::unsupported(
            "indirect or method calls are not supported in Phase 2",
            callee.span,
        ));
    };

    let fn_sym = match ctx.resolve_node_resolution(callee.id, callee.span)? {
        Resolution::Symbol(id) => id,
        _ => {
            return Err(CodegenError::semantic_inconsistency(
                format!("callee `{}` did not resolve to a function symbol", callee_ident.as_str()),
                callee.span,
            ));
        }
    };

    let fn_val = ctx.functions.get(&fn_sym).copied().ok_or_else(|| {
        CodegenError::unsupported(
            format!(
                "callee `{}` is not a user-defined top-level function supported in Phase 2",
                callee_ident.as_str()
            ),
            callee.span,
        )
    })?;
    let fn_decl = ctx.fn_decls.get(&fn_sym).copied().ok_or_else(|| {
        CodegenError::semantic_inconsistency(
            format!("missing AST declaration for function `{}`", callee_ident.as_str()),
            callee.span,
        )
    })?;
    let param_syms = match &ctx.model.symbols.get(fn_sym).kind {
        SymbolKind::Function { params, .. } => params.clone(),
        _ => {
            return Err(CodegenError::semantic_inconsistency(
                format!("symbol `{}` is not a function", callee_ident.as_str()),
                callee.span,
            ));
        }
    };

    // Evaluate all explicitly supplied arguments left-to-right before binding any defaults.
    let mut arg_vals: Vec<BasicValueEnum<'ctx>> = Vec::with_capacity(fn_decl.params.params.len());
    for arg in args {
        arg_vals.push(emit_rvalue(ctx, &arg.expr)?);
    }

    if arg_vals.len() < fn_decl.params.params.len() {
        if param_syms.len() != fn_decl.params.params.len() {
            return Err(CodegenError::semantic_inconsistency(
                format!(
                    "parameter symbol count mismatch for `{}`",
                    callee_ident.as_str()
                ),
                fn_decl.params.span,
            ));
        }

        // Temporarily bind already-evaluated arguments to their parameter symbols so defaults
        // like `b = a * 2` resolve cleanly without colliding with active recursive frames.
        let saved_slots: Vec<(SymbolId, Option<LocalSlot<'ctx>>)> = param_syms
            .iter()
            .map(|&sym_id| (sym_id, ctx.locals.remove(&sym_id)))
            .collect();

        // Bind each provided argument into a temporary slot so subsequent default expressions
        // can load earlier parameters via their `SymbolId`.
        let fill_res = (|| -> Result<(), CodegenError> {
            for (idx, val) in arg_vals.iter().copied().enumerate() {
                if let BindingTarget::Ident(ident) = &fn_decl.params.params[idx].target {
                    let param_sym = param_syms[idx];
                    let param_ty_id =
                        ctx.resolve_symbol_type(param_sym, fn_decl.params.params[idx].span)?;
                    let basic_ty =
                        ctx.types
                            .lower_basic_type(param_ty_id, fn_decl.params.params[idx].span)?;
                    let tmp_ptr = ctx.create_entry_block_alloca(basic_ty, ident.as_str())?;
                    ctx.builder.build_store(tmp_ptr, val).map_err(|err| {
                        CodegenError::ir_generation(
                            format!("failed to bind argument `{}` for default eval: {err}", ident.as_str()),
                            expr.span,
                        )
                    })?;
                    ctx.locals.insert(
                        param_sym,
                        LocalSlot {
                            ptr: tmp_ptr,
                            ty: basic_ty,
                        },
                    );
                }
            }

            let provided_len = arg_vals.len();
            for idx in provided_len..fn_decl.params.params.len() {
                let param_ast = &fn_decl.params.params[idx];
                let def_expr = param_ast.default.as_ref().ok_or_else(|| {
                    CodegenError::semantic_inconsistency(
                        format!(
                            "missing default expression for omitted parameter #{} of `{}`",
                            idx,
                            callee_ident.as_str()
                        ),
                        expr.span,
                    )
                })?;
                let def_val = emit_rvalue(ctx, def_expr)?;
                arg_vals.push(def_val);

                // Bind each evaluated default value too so later defaults can chain off it (e.g. `c = b + 1`).
                if let BindingTarget::Ident(ident) = &param_ast.target {
                    let param_sym = param_syms[idx];
                    let param_ty_id = ctx.resolve_symbol_type(param_sym, param_ast.span)?;
                    let basic_ty = ctx.types.lower_basic_type(param_ty_id, param_ast.span)?;
                    let tmp_ptr = ctx.create_entry_block_alloca(basic_ty, ident.as_str())?;
                    ctx.builder.build_store(tmp_ptr, def_val).map_err(|err| {
                        CodegenError::ir_generation(
                            format!("failed to bind default parameter `{}`: {err}", ident.as_str()),
                            param_ast.span,
                        )
                    })?;
                    ctx.locals.insert(
                        param_sym,
                        LocalSlot {
                            ptr: tmp_ptr,
                            ty: basic_ty,
                        },
                    );
                }
            }
            Ok(())
        })();

        // Always restore outer `ctx.locals` bindings before propagating any error from `fill_res`.
        for (sym_id, prev_slot) in saved_slots {
            match prev_slot {
                Some(slot) => {
                    ctx.locals.insert(sym_id, slot);
                }
                None => {
                    ctx.locals.remove(&sym_id);
                }
            }
        }
        fill_res?;
    }

    let meta_args: Vec<BasicMetadataValueEnum<'ctx>> =
        arg_vals.into_iter().map(Into::into).collect();
    let call_site = ctx
        .builder
        .build_call(fn_val, &meta_args, callee_ident.as_str())
        .map_err(|err| {
            CodegenError::ir_generation(
                format!("failed to emit call to `{}`: {err}", callee_ident.as_str()),
                expr.span,
            )
        })?;

    // Diverging `never` calls never return to the caller, so seal the block with `unreachable`.
    let ret_ty = ctx.canonical_ty(ctx.resolve_node_type(expr.id, expr.span)?, expr.span)?;
    if ret_ty == ctx.model.types.never() {
        ctx.builder.build_unreachable().map_err(|err| {
            CodegenError::ir_generation(
                format!("failed to emit `unreachable` after `never` call: {err}"),
                expr.span,
            )
        })?;
        return Ok(None);
    }

    Ok(call_site.try_as_basic_value().basic())
}
