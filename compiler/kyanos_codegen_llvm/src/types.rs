// Copyright (c) 2026 ma5a10
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Semantic-to-LLVM type lowering, caching, and struct layout storage.

use std::collections::{HashMap, HashSet};

use inkwell::context::Context;
use inkwell::types::{BasicMetadataTypeEnum, BasicType, BasicTypeEnum, FunctionType, StructType};
use inkwell::AddressSpace;
use kyanos_ast::Span;
use kyanos_sema::{
    FunctionTy, PointerWidth, PrimitiveTy, SemanticModel, SymbolId, SymbolKind, Ty, TyId,
};

use crate::error::CodegenError;

/// Classification of a lowered Kyanos type without exposing `inkwell` types in public APIs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LoweredTypeKind {
    /// Concrete LLVM first-class basic type usable in variables, parameters, and fields.
    Basic,
    /// Unit `void` return type (not valid in value positions).
    Void,
    /// Diverging `never` return type (not valid in value positions).
    Never,
}

/// Publicly inspectable description of a lowered LLVM type for diagnostics and tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoweredTypeDesc {
    /// Printed LLVM IR type syntax (e.g. `"i32"`, `"double"`, `"ptr"`, `"void"`).
    pub llvm_ir: String,
    /// Classification distinguishing value types from `void` and `never`.
    pub kind: LoweredTypeKind,
}

/// Internal lowered LLVM type representation used inside `kyanos_codegen_llvm`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LoweredType<'ctx> {
    /// First-class LLVM basic type.
    Basic(BasicTypeEnum<'ctx>),
    /// Unit `void` return type.
    Void,
    /// Diverging `never` return type.
    Never,
}

/// Deterministic field layout and LLVM struct type metadata for a value-type `struct`.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub(crate) struct StructLayout<'ctx> {
    pub llvm_ty: StructType<'ctx>,
    pub field_indices: HashMap<SymbolId, u32>,
    pub field_order: Vec<SymbolId>,
    pub field_types: Vec<TyId>,
}

/// Cached converter mapping Kyanos [`TyId`] values to LLVM IR types.
pub(crate) struct TypeMapper<'ctx, 'a> {
    context: &'ctx Context,
    model: &'a SemanticModel,
    pointer_width: PointerWidth,
    cache: HashMap<TyId, LoweredType<'ctx>>,
    struct_layouts: HashMap<SymbolId, StructLayout<'ctx>>,
}

impl<'ctx, 'a> TypeMapper<'ctx, 'a> {
    /// Creates a new [`TypeMapper`] for `context`, `model`, and target `pointer_width`.
    pub(crate) fn new(
        context: &'ctx Context,
        model: &'a SemanticModel,
        pointer_width: PointerWidth,
    ) -> Self {
        Self {
            context,
            model,
            pointer_width,
            cache: HashMap::new(),
            struct_layouts: HashMap::new(),
        }
    }

    /// Registers a lowered [`StructLayout`] for nominal struct symbol `sym`.
    #[allow(dead_code)]
    pub(crate) fn register_struct_layout(&mut self, sym: SymbolId, layout: StructLayout<'ctx>) {
        self.cache.clear();
        self.struct_layouts.insert(sym, layout);
    }

    /// Returns the registered [`StructLayout`] for `sym`, if present.
    #[allow(dead_code)]
    pub(crate) fn struct_layout(&self, sym: SymbolId) -> Option<&StructLayout<'ctx>> {
        self.struct_layouts.get(&sym)
    }

    /// Lowers `ty_id` to an internal [`LoweredType`], rejecting unsupported or unresolved types.
    pub(crate) fn lower_type(
        &mut self,
        ty_id: TyId,
        span: Span,
    ) -> Result<LoweredType<'ctx>, CodegenError> {
        let mut active_aliases = HashSet::new();
        self.lower_type_inner(ty_id, span, &mut active_aliases)
    }

    /// Lowers `ty_id` to a first-class [`BasicTypeEnum`], rejecting `void` and `never`.
    pub(crate) fn lower_basic_type(
        &mut self,
        ty_id: TyId,
        span: Span,
    ) -> Result<BasicTypeEnum<'ctx>, CodegenError> {
        match self.lower_type(ty_id, span)? {
            LoweredType::Basic(basic) => Ok(basic),
            LoweredType::Void => Err(CodegenError::semantic_inconsistency(
                "`void` cannot be used as a value, parameter, or field type",
                span,
            )),
            LoweredType::Never => Err(CodegenError::semantic_inconsistency(
                "`never` cannot be used as a value, parameter, or field type",
                span,
            )),
        }
    }

    /// Lowers a semantic [`FunctionTy`] signature into an LLVM [`FunctionType`].
    pub(crate) fn lower_function_type(
        &mut self,
        fn_ty: &FunctionTy,
        span: Span,
    ) -> Result<FunctionType<'ctx>, CodegenError> {
        if fn_ty.type_param_count > 0 {
            return Err(CodegenError::unsupported(
                "generic functions are not supported in codegen MVP",
                span,
            ));
        }
        if fn_ty.is_variadic {
            return Err(CodegenError::unsupported(
                "variadic functions are not supported in codegen MVP",
                span,
            ));
        }

        let mut param_tys: Vec<BasicMetadataTypeEnum<'ctx>> =
            Vec::with_capacity(fn_ty.params.len());
        for param in &fn_ty.params {
            if param.is_rest {
                return Err(CodegenError::unsupported(
                    "rest parameters are not supported in codegen MVP",
                    span,
                ));
            }
            let basic = self.lower_basic_type(param.ty, span)?;
            param_tys.push(basic.into());
        }

        match self.lower_type(fn_ty.ret, span)? {
            LoweredType::Basic(ret_ty) => Ok(ret_ty.fn_type(&param_tys, false)),
            LoweredType::Void | LoweredType::Never => {
                Ok(self.context.void_type().fn_type(&param_tys, false))
            }
        }
    }

    /// Lowers `ty_id` and returns a facade [`LoweredTypeDesc`] suitable for external callers.
    pub(crate) fn describe_type(
        &mut self,
        ty_id: TyId,
        span: Span,
    ) -> Result<LoweredTypeDesc, CodegenError> {
        match self.lower_type(ty_id, span)? {
            LoweredType::Basic(basic) => Ok(LoweredTypeDesc {
                llvm_ir: basic.print_to_string().to_string(),
                kind: LoweredTypeKind::Basic,
            }),
            LoweredType::Void => Ok(LoweredTypeDesc {
                llvm_ir: "void".to_string(),
                kind: LoweredTypeKind::Void,
            }),
            LoweredType::Never => Ok(LoweredTypeDesc {
                llvm_ir: "void".to_string(),
                kind: LoweredTypeKind::Never,
            }),
        }
    }

    /// Recursively lowers `ty_id` while guarding against cyclic type aliases.
    fn lower_type_inner(
        &mut self,
        ty_id: TyId,
        span: Span,
        active_aliases: &mut HashSet<SymbolId>,
    ) -> Result<LoweredType<'ctx>, CodegenError> {
        if let Some(&cached) = self.cache.get(&ty_id) {
            return Ok(cached);
        }

        let ty = self.lookup_ty(ty_id, span)?.clone();
        let lowered = match &ty {
            Ty::Primitive(prim) => self.lower_primitive(*prim, span)?,
            Ty::Pointer { elem, .. } | Ty::Reference { elem, .. } => {
                self.validate_pointee_type(*elem, span)?;
                LoweredType::Basic(self.context.ptr_type(AddressSpace::default()).into())
            }
            Ty::Named { symbol, type_args } => {
                if !type_args.is_empty() {
                    return Err(CodegenError::unsupported(
                        "generic nominal types are not supported in codegen MVP",
                        span,
                    ));
                }
                self.lower_named_type(*symbol, span, active_aliases)?
            }
            Ty::FixedArray { .. } => {
                return Err(CodegenError::unsupported(
                    "fixed-size array types are not supported in codegen MVP",
                    span,
                ));
            }
            Ty::Tuple(_) => {
                return Err(CodegenError::unsupported(
                    "tuple types are not supported in codegen MVP",
                    span,
                ));
            }
            Ty::AnonymousStruct { .. } => {
                return Err(CodegenError::unsupported(
                    "anonymous struct types are not supported in codegen MVP",
                    span,
                ));
            }
            Ty::Function(_) => {
                return Err(CodegenError::unsupported(
                    "first-class function and closure values are not supported in codegen MVP",
                    span,
                ));
            }
            Ty::TypeParam { .. } => {
                return Err(CodegenError::unsupported(
                    "generic type parameters are not supported in codegen MVP",
                    span,
                ));
            }
            Ty::SelfType => {
                return Err(CodegenError::unsupported(
                    "`Self` type is not supported in codegen MVP",
                    span,
                ));
            }
            Ty::Error | Ty::TypeVar(_) | Ty::IntLiteral(_) => {
                return Err(CodegenError::semantic_inconsistency(
                    "unresolved or erroneous semantic type reached code generation",
                    span,
                ));
            }
        };

        self.cache.insert(ty_id, lowered);
        Ok(lowered)
    }

    /// Looks up `ty_id` in the semantic [`TypeInterner`] with bounds validation.
    fn lookup_ty(&self, ty_id: TyId, span: Span) -> Result<&Ty, CodegenError> {
        if ty_id.is_dummy() || ty_id.as_usize() >= self.model.types.len() {
            return Err(CodegenError::semantic_inconsistency(
                format!(
                    "invalid or dummy `TyId` ({}) in semantic model",
                    ty_id.as_u32()
                ),
                span,
            ));
        }
        Ok(self.model.types.get(ty_id))
    }

    /// Validates that a pointer or reference pointee type is resolved in the semantic model.
    fn validate_pointee_type(&self, elem: TyId, span: Span) -> Result<(), CodegenError> {
        let elem_ty = self.lookup_ty(elem, span)?;
        if matches!(elem_ty, Ty::Error | Ty::TypeVar(_) | Ty::IntLiteral(_)) {
            return Err(CodegenError::semantic_inconsistency(
                "pointer or reference target has an unresolved semantic type",
                span,
            ));
        }
        Ok(())
    }

    /// Lowers a canonical [`PrimitiveTy`] to its LLVM representation.
    fn lower_primitive(
        &self,
        prim: PrimitiveTy,
        span: Span,
    ) -> Result<LoweredType<'ctx>, CodegenError> {
        let lowered = match prim {
            PrimitiveTy::I8 | PrimitiveTy::U8 => LoweredType::Basic(self.context.i8_type().into()),
            PrimitiveTy::I16 | PrimitiveTy::U16 => {
                LoweredType::Basic(self.context.i16_type().into())
            }
            PrimitiveTy::I32 | PrimitiveTy::U32 => {
                LoweredType::Basic(self.context.i32_type().into())
            }
            PrimitiveTy::I64 | PrimitiveTy::U64 => {
                LoweredType::Basic(self.context.i64_type().into())
            }
            PrimitiveTy::Isize | PrimitiveTy::Usize => {
                let int_ty = match self.pointer_width {
                    PointerWidth::Bits32 => self.context.i32_type(),
                    PointerWidth::Bits64 => self.context.i64_type(),
                };
                LoweredType::Basic(int_ty.into())
            }
            PrimitiveTy::F32 => LoweredType::Basic(self.context.f32_type().into()),
            PrimitiveTy::F64 => LoweredType::Basic(self.context.f64_type().into()),
            PrimitiveTy::Bool => LoweredType::Basic(self.context.bool_type().into()),
            PrimitiveTy::Char => LoweredType::Basic(self.context.i32_type().into()),
            PrimitiveTy::Rawptr => {
                LoweredType::Basic(self.context.ptr_type(AddressSpace::default()).into())
            }
            PrimitiveTy::Void => LoweredType::Void,
            PrimitiveTy::Never => LoweredType::Never,
            PrimitiveTy::String => {
                return Err(CodegenError::unsupported(
                    "`string` type is not supported in codegen MVP",
                    span,
                ));
            }
        };
        Ok(lowered)
    }

    /// Lowers a nominal or alias symbol reference into an LLVM type.
    fn lower_named_type(
        &mut self,
        symbol: SymbolId,
        span: Span,
        active_aliases: &mut HashSet<SymbolId>,
    ) -> Result<LoweredType<'ctx>, CodegenError> {
        if symbol.is_dummy() || symbol.as_usize() >= self.model.symbols.symbol_count() {
            return Err(CodegenError::semantic_inconsistency(
                format!(
                    "invalid or dummy `SymbolId` ({}) in nominal type reference",
                    symbol.as_u32()
                ),
                span,
            ));
        }

        let sym = self.model.symbols.get(symbol);
        let sym_name = sym.name.as_str();
        match &sym.kind {
            SymbolKind::Struct { .. } => {
                if let Some(layout) = self.struct_layouts.get(&symbol) {
                    Ok(LoweredType::Basic(layout.llvm_ty.into()))
                } else {
                    Err(CodegenError::unsupported(
                        format!(
                            "`struct {sym_name}` lowering is not yet available (scheduled for Phase 4)"
                        ),
                        span,
                    ))
                }
            }
            SymbolKind::TypeAlias {
                target: Some(target_ty),
                ..
            } => {
                let target_ty = *target_ty;
                if !active_aliases.insert(symbol) {
                    return Err(CodegenError::semantic_inconsistency(
                        format!("cyclic type alias `{sym_name}` reached code generation"),
                        span,
                    ));
                }
                let result = self.lower_type_inner(target_ty, span, active_aliases);
                active_aliases.remove(&symbol);
                result
            }
            SymbolKind::TypeAlias { target: None, .. } => {
                Err(CodegenError::semantic_inconsistency(
                    format!("type alias `{sym_name}` has no resolved target type"),
                    span,
                ))
            }
            SymbolKind::Class { .. } => Err(CodegenError::unsupported(
                format!("`class {sym_name}` is not supported in codegen MVP"),
                span,
            )),
            SymbolKind::Interface { .. } => Err(CodegenError::unsupported(
                format!("`interface {sym_name}` is not supported in codegen MVP"),
                span,
            )),
            SymbolKind::Enum { .. } => Err(CodegenError::unsupported(
                format!("`enum {sym_name}` is not supported in codegen MVP"),
                span,
            )),
            _ => Err(CodegenError::semantic_inconsistency(
                format!("symbol `{sym_name}` is not a valid codegen type"),
                span,
            )),
        }
    }
}
