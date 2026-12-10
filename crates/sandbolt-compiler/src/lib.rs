//! Lower validated ECMAScript into a verified bytecode image.

#![deny(unsafe_code)]

mod assemble;
mod class;
mod emit;
mod expr;
mod module;
mod pattern;
mod resolve;
mod stmt;

use sandbolt_bytecode::ProgramImage;
use sandbolt_syntax::{ParseErrorKind, ParseOptions, ParsedProgram, SourceText};
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompileError {
    Syntax {
        message: String,
        line: u32,
        col: u32,
    },
    OutOfMemory,
    StackOverflow,
    Lowering {
        message: String,
        line: u32,
        col: u32,
    },
    Bytecode(String),
}

impl fmt::Display for CompileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Syntax { message, line, col } | Self::Lowering { message, line, col } => {
                write!(f, "{line}:{col}: {message}")
            }
            Self::OutOfMemory => f.write_str("Compiler memory limit exceeded"),
            Self::StackOverflow => f.write_str("Compiler stack limit exceeded"),
            Self::Bytecode(message) => write!(f, "Invalid compiler output at {message}"),
        }
    }
}

impl std::error::Error for CompileError {}

pub fn compile_source(
    source: &SourceText,
    opts: ParseOptions,
) -> Result<ProgramImage, CompileError> {
    let program = sandbolt_syntax::parse(source, opts).map_err(|error| match error.kind {
        ParseErrorKind::OutOfMemory => CompileError::OutOfMemory,
        ParseErrorKind::StackOverflow => CompileError::StackOverflow,
        ParseErrorKind::Syntax => CompileError::Syntax {
            message: error.message,
            line: error.line,
            col: error.col,
        },
    })?;
    compile_program(source, &program, opts)
}

/// Compile the validated tree returned by [`sandbolt_syntax::parse`] with the same source and options.
pub fn compile_program(
    source: &SourceText,
    program: &ParsedProgram,
    opts: ParseOptions,
) -> Result<ProgramImage, CompileError> {
    let depth = opts
        .max_depth
        .min(source.as_bytes().len().saturating_add(1));
    sandbolt_syntax::run_deep(depth, opts.native_stack, |stack| {
        emit::compile(source, program, opts, stack)
    })
    .unwrap_or(Err(CompileError::OutOfMemory))
}
