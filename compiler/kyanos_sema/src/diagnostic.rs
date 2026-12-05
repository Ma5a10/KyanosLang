// Copyright (c) 2026 ma5a10
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Diagnostic code taxonomy and builder helpers for `kyanos_sema`.

use std::fmt;

use kyanos_ast::Span;
use kyanos_diag::{Diagnostic, FileId};

/// Categorized diagnostic codes emitted by `kyanos_sema`.
///
/// Code ranges:
/// - `E1xxx`: Name & scope resolution
/// - `E2xxx`: Type resolution, inference & subtyping
/// - `E3xxx`: Control flow, mutability & safety
/// - `E4xxx`: C-FFI & `unsafe`
/// - `E5xxx`: Module system & compiler limits
/// - `W1xxx`: Semantic warnings
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SemaErrorCode {
    // E1xxx: Name & Scope Resolution
    UndefinedSymbol,
    UndefinedType,
    DuplicateDefinition,
    DuplicateMember,
    InaccessibleMember,
    UndefinedMember,
    InvalidSelfOrSuper,

    // E2xxx: Type Resolution, Inference & Subtyping
    TypeMismatch,
    CyclicTypeAlias,
    CyclicInheritance,
    RecursiveValueType,
    InvalidCastOrOperator,
    ArgumentCountMismatch,
    MissingTypeAnnotation,
    CannotInferWithoutContext,
    GenericArgumentError,
    InterfaceConformanceError,
    IntegerLiteralOutOfRange,
    InvalidFixedArraySize,
    InvalidObjectOrDictLiteral,

    // E3xxx: Control Flow, Mutability & Safety
    UseBeforeAssignment,
    ImmutableMutation,
    MutatingMethodOnConst,
    NonExhaustiveSwitch,
    MissingReturn,
    InvalidControlFlowContext,
    ReferenceEscape,

    // E4xxx: C-FFI & unsafe
    UnsafeRequired,
    NotFfiSafe,
    ClosureInFfiCallback,
    InvalidExternOrAttribute,
    CStringSafetyViolation,

    // E5xxx: Module System & Limits
    ModuleNotFound,
    CyclicModuleDependency,
    UnresolvedImportExport,
    LimitExceeded,

    // W1xxx: Warnings
    UnusedBinding,
    UnreachableCode,
}

impl SemaErrorCode {
    /// Returns the string code (e.g. `"E1001"`, `"W1001"`).
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UndefinedSymbol => "E1001",
            Self::UndefinedType => "E1002",
            Self::DuplicateDefinition => "E1003",
            Self::DuplicateMember => "E1004",
            Self::InaccessibleMember => "E1005",
            Self::UndefinedMember => "E1006",
            Self::InvalidSelfOrSuper => "E1007",

            Self::TypeMismatch => "E2001",
            Self::CyclicTypeAlias => "E2002",
            Self::CyclicInheritance => "E2003",
            Self::RecursiveValueType => "E2004",
            Self::InvalidCastOrOperator => "E2005",
            Self::ArgumentCountMismatch => "E2006",
            Self::MissingTypeAnnotation => "E2007",
            Self::CannotInferWithoutContext => "E2008",
            Self::GenericArgumentError => "E2009",
            Self::InterfaceConformanceError => "E2010",
            Self::IntegerLiteralOutOfRange => "E2011",
            Self::InvalidFixedArraySize => "E2012",
            Self::InvalidObjectOrDictLiteral => "E2013",

            Self::UseBeforeAssignment => "E3001",
            Self::ImmutableMutation => "E3002",
            Self::MutatingMethodOnConst => "E3003",
            Self::NonExhaustiveSwitch => "E3004",
            Self::MissingReturn => "E3005",
            Self::InvalidControlFlowContext => "E3006",
            Self::ReferenceEscape => "E3007",

            Self::UnsafeRequired => "E4001",
            Self::NotFfiSafe => "E4002",
            Self::ClosureInFfiCallback => "E4003",
            Self::InvalidExternOrAttribute => "E4004",
            Self::CStringSafetyViolation => "E4005",

            Self::ModuleNotFound => "E5001",
            Self::CyclicModuleDependency => "E5002",
            Self::UnresolvedImportExport => "E5003",
            Self::LimitExceeded => "E5004",

            Self::UnusedBinding => "W1001",
            Self::UnreachableCode => "W1002",
        }
    }
}

impl fmt::Display for SemaErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Builds an error-level [`Diagnostic`] with a primary span in `file_id`.
#[inline]
pub fn error(
    code: SemaErrorCode,
    file_id: FileId,
    span: Span,
    message: impl Into<String>,
) -> Diagnostic {
    Diagnostic::error(message)
        .with_code(code.as_str())
        .with_primary_span(file_id, span)
}

/// Builds a warning-level [`Diagnostic`] with a primary span in `file_id`.
#[inline]
pub fn warning(
    code: SemaErrorCode,
    file_id: FileId,
    span: Span,
    message: impl Into<String>,
) -> Diagnostic {
    Diagnostic::warning(message)
        .with_code(code.as_str())
        .with_primary_span(file_id, span)
}

/// Builds a duplicate definition error (`E1003`) pointing to both the redeclaration and prior declaration.
pub fn duplicate_definition(
    file_id: FileId,
    span: Span,
    name: &str,
    prev_file_id: FileId,
    prev_span: Span,
) -> Diagnostic {
    let mut diag = Diagnostic::error(format!("Duplicate definition of `{}`", name))
        .with_code(SemaErrorCode::DuplicateDefinition.as_str())
        .with_primary_label(file_id, span, format!("`{}` redefined here", name));
    if !prev_span.is_dummy() {
        diag = diag.with_secondary_label(
            prev_file_id,
            prev_span,
            format!("previous definition of `{}` is here", name),
        );
    }
    diag
}

/// Builds an undefined symbol error (`E1001`).
pub fn undefined_symbol(file_id: FileId, span: Span, name: &str) -> Diagnostic {
    Diagnostic::error(format!("Cannot find symbol `{}` in this scope", name))
        .with_code(SemaErrorCode::UndefinedSymbol.as_str())
        .with_primary_label(file_id, span, "not found in this scope")
}

/// Builds an undefined type error (`E1002`).
pub fn undefined_type(file_id: FileId, span: Span, name: &str) -> Diagnostic {
    Diagnostic::error(format!("Cannot find type `{}` in this scope", name))
        .with_code(SemaErrorCode::UndefinedType.as_str())
        .with_primary_label(file_id, span, "unknown type")
}

/// Builds a type mismatch error (`E2001`).
pub fn type_mismatch(file_id: FileId, span: Span, expected: &str, found: &str) -> Diagnostic {
    Diagnostic::error(format!(
        "Type mismatch: expected `{}`, found `{}`",
        expected, found
    ))
    .with_code(SemaErrorCode::TypeMismatch.as_str())
    .with_primary_label(
        file_id,
        span,
        format!("expected `{}`, found `{}`", expected, found),
    )
}
