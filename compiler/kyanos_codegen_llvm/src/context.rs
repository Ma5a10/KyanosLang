// Copyright (c) 2026 ma5a10
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Internal LLVM code generation context holding module state, symbol slots, and types.

use std::collections::HashMap;

use inkwell::basic_block::BasicBlock;
use inkwell::builder::Builder;
use inkwell::context::Context;
use inkwell::module::Module;
use inkwell::types::BasicTypeEnum;
use inkwell::values::{FunctionValue, GlobalValue, PointerValue};
use kyanos_ast::{Program, Span};
use kyanos_diag::FileId;
use kyanos_sema::{ModuleId, ModuleSema, SemanticModel, SymbolId};

use crate::error::CodegenError;
use crate::types::TypeMapper;
use crate::CodegenOptions;

/// Stack `alloca` slot and element type tracked for a local variable or parameter.
#[derive(Debug, Clone, Copy)]
#[allow(dead_code)]
pub(crate) struct LocalSlot<'ctx> {
    pub ptr: PointerValue<'ctx>,
    pub ty: BasicTypeEnum<'ctx>,
}

/// LLVM global variable handle and element type tracked for a module-level variable.
#[derive(Debug, Clone, Copy)]
#[allow(dead_code)]
pub(crate) struct GlobalSlot<'ctx> {
    pub global: GlobalValue<'ctx>,
    pub ty: BasicTypeEnum<'ctx>,
}

/// Active loop branch targets pushed onto the control-flow stack.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub(crate) struct LoopTarget<'ctx> {
    pub label: Option<String>,
    pub continue_bb: BasicBlock<'ctx>,
    pub break_bb: BasicBlock<'ctx>,
}

/// Mutable state shared across LLVM IR declaration and emission passes.
#[allow(dead_code)]
pub(crate) struct CodegenCtx<'ctx, 'a> {
    pub context: &'ctx Context,
    pub module: Module<'ctx>,
    pub builder: Builder<'ctx>,
    pub program: &'a Program,
    pub model: &'a SemanticModel,
    pub module_id: ModuleId,
    pub file_id: FileId,
    pub options: CodegenOptions,
    pub types: TypeMapper<'ctx, 'a>,
    pub functions: HashMap<SymbolId, FunctionValue<'ctx>>,
    pub globals: HashMap<SymbolId, GlobalSlot<'ctx>>,
    pub locals: HashMap<SymbolId, LocalSlot<'ctx>>,
    pub loop_stack: Vec<LoopTarget<'ctx>>,
    pub block_break_targets: HashMap<String, BasicBlock<'ctx>>,
}

impl<'ctx, 'a> CodegenCtx<'ctx, 'a> {
    /// Initializes a [`CodegenCtx`] for the entry module of `model`.
    pub(crate) fn new(
        context: &'ctx Context,
        program: &'a Program,
        model: &'a SemanticModel,
        options: CodegenOptions,
    ) -> Result<Self, CodegenError> {
        let entry = model.entry_module().ok_or_else(|| {
            CodegenError::semantic_inconsistency(
                "semantic model has no entry module for code generation",
                Span::DUMMY,
            )
        })?;
        let module = context.create_module(&options.module_name);
        let builder = context.create_builder();
        let types = TypeMapper::new(context, model, options.pointer_width);

        Ok(Self {
            context,
            module,
            builder,
            program,
            model,
            module_id: entry.module_id,
            file_id: entry.file_id,
            options,
            types,
            functions: HashMap::new(),
            globals: HashMap::new(),
            locals: HashMap::new(),
            loop_stack: Vec::new(),
            block_break_targets: HashMap::new(),
        })
    }

    /// Returns the [`ModuleSema`] side-table for the active entry module.
    #[allow(dead_code)]
    #[inline]
    pub(crate) fn entry_module(&self) -> &ModuleSema {
        self.model
            .module(self.module_id)
            .expect("entry module must remain valid in SemanticModel")
    }

    /// Attaches the active [`FileId`] to `err` when it does not already specify one.
    #[inline]
    pub(crate) fn attach_file(&self, mut err: CodegenError) -> CodegenError {
        if err.file_id.is_none() {
            err.file_id = Some(self.file_id);
        }
        err
    }

    /// Verifies the constructed LLVM module and maps failures to `E6004`.
    pub(crate) fn verify(&self) -> Result<(), CodegenError> {
        self.module.verify().map_err(|err| {
            CodegenError::verification_failed(format!(
                "LLVM module verification failed: {}",
                err.to_string()
            ))
            .with_file_id(self.file_id)
        })
    }

    /// Renders the generated LLVM IR module to a string.
    pub(crate) fn print_ir(&self) -> String {
        self.module.print_to_string().to_string()
    }

    /// Consumes the context and returns the underlying LLVM [`Module`].
    pub(crate) fn into_module(self) -> Module<'ctx> {
        self.module
    }
}
