//! ECMAScript source text, tokens, and validated syntax trees.

#![deny(unsafe_code)]

mod ast;
#[doc(hidden)]
pub mod hash;
mod lexer;
mod parser;
mod source;
mod stack;
mod validate;

#[cfg(test)]
mod tests;

pub use ast::*;
pub use lexer::{Lexer, LexicalGoal, Token, TokenKind};
pub use source::{SourceText, Span};
pub use stack::{DEFAULT_NATIVE_STACK, StackLimit, run_deep, stack_address};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParseGoal {
    Script,
    Module,
    FunctionBody {
        is_async: bool,
        is_generator: bool,
    },
    DirectEval {
        allow_new_target: bool,
        allow_super_property: bool,
        allow_super_call: bool,
        in_class_field_init: bool,
        /// A `with` statement's object encloses the eval, so a call through a
        /// name the eval code doesn't declare can take that object as `this`.
        in_with: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrivateNameKind {
    Field,
    Method,
    Accessor,
}

/// How to parse and compile a source. Start from `ParseOptions::default()`
/// and change what differs with the `with_*` setters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct ParseOptions<'a> {
    pub goal: ParseGoal,
    pub strict: bool,
    pub annex_b: bool,
    /// Private names visible to direct eval, innermost first, without the `#` prefix.
    pub enclosing_private_names: &'a [(String, PrivateNameKind)],
    pub max_depth: usize,
    pub max_bytes: usize,
    /// The number of bytes of the caller's native stack available for
    /// parsing and compilation. Defaults to [`DEFAULT_NATIVE_STACK`]. If
    /// the source nests too deeply for that stack, the parser tries again
    /// on a thread with its own stack. On wasm there's no helper thread, so
    /// parsing fails with a depth error instead.
    pub native_stack: usize,
    /// The seed for hashing names in the parser and compiler. A script that
    /// doesn't know the seed can't choose names that all collide. By
    /// default each parse and each compilation derives a seed from the
    /// standard library's hash keys. These keys are fixed on
    /// wasm32-unknown-unknown, so the seeds are predictable there.
    pub hash_seed: Option<u64>,
}

impl Default for ParseOptions<'_> {
    fn default() -> Self {
        Self {
            goal: ParseGoal::Script,
            strict: false,
            annex_b: true,
            enclosing_private_names: &[],
            max_depth: 512,
            max_bytes: 32 * 1024 * 1024,
            native_stack: DEFAULT_NATIVE_STACK,
            hash_seed: None,
        }
    }
}

impl<'a> ParseOptions<'a> {
    pub fn with_goal(mut self, goal: ParseGoal) -> Self {
        self.goal = goal;
        self
    }

    pub fn with_strict(mut self, strict: bool) -> Self {
        self.strict = strict;
        self
    }

    pub fn with_annex_b(mut self, annex_b: bool) -> Self {
        self.annex_b = annex_b;
        self
    }

    pub fn with_enclosing_private_names(mut self, names: &'a [(String, PrivateNameKind)]) -> Self {
        self.enclosing_private_names = names;
        self
    }

    pub fn with_max_depth(mut self, max_depth: usize) -> Self {
        self.max_depth = max_depth;
        self
    }

    pub fn with_max_bytes(mut self, max_bytes: usize) -> Self {
        self.max_bytes = max_bytes;
        self
    }

    pub fn with_native_stack(mut self, bytes: usize) -> Self {
        self.native_stack = bytes;
        self
    }

    pub fn with_hash_seed(mut self, seed: u64) -> Self {
        self.hash_seed = Some(seed);
        self
    }

    /// The hasher of the seed set, or of one drawn now.
    #[doc(hidden)]
    pub fn hash_state(&self) -> hash::SeededState {
        hash::SeededState::new(self.hash_seed)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseErrorKind {
    Syntax,
    OutOfMemory,
    StackOverflow,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    pub kind: ParseErrorKind,
    pub message: String,
    pub span: Span,
    pub line: u32,
    pub col: u32,
}

impl ParseError {
    fn new(source: &SourceText, kind: ParseErrorKind, span: Span, message: &str) -> Self {
        let (line, col) = source.line_col(span.start);
        Self {
            kind,
            message: message.into(),
            span,
            line,
            col,
        }
    }
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}: {}", self.line, self.col, self.message)
    }
}

impl std::error::Error for ParseError {}

pub fn parse(source: &SourceText, opts: ParseOptions) -> Result<ParsedProgram, ParseError> {
    parse_with(source, opts, None)
}

#[derive(Clone, Copy)]
struct DynamicFunction {
    parameters: Span,
    body: Span,
    is_async: bool,
    is_generator: bool,
}

/// Returns the three strings the Function constructor inserts before the
/// parameters, between the parameters and the body, and after the body.
pub fn dynamic_function_frame(is_async: bool, is_generator: bool) -> [&'static str; 3] {
    let prefix = match (is_async, is_generator) {
        (true, true) => "(async function* anonymous(",
        (true, false) => "(async function anonymous(",
        (false, true) => "(function* anonymous(",
        (false, false) => "(function anonymous(",
    };
    [prefix, "\n) {\n", "\n})"]
}

/// Parses `source` for a Function constructor. The frame from
/// [`dynamic_function_frame`] surrounds the parameter text and the body.
/// The parameter text has `parameters_len` units. The parser treats the
/// parameters and body as separate inputs.
///
/// # Panics
///
/// When `source` doesn't hold that frame.
pub fn parse_dynamic_function(
    source: &SourceText,
    parameters_len: usize,
    is_async: bool,
    is_generator: bool,
    opts: ParseOptions,
) -> Result<ParsedProgram, ParseError> {
    let [prefix, separator, suffix] = dynamic_function_frame(is_async, is_generator);
    let units = &source.units;
    let parameters = prefix.len()..prefix.len().saturating_add(parameters_len);
    let framed = |at: usize, text: &str| {
        units
            .get(at..)
            .and_then(|rest| rest.get(..text.len()))
            .is_some_and(|found| found.iter().copied().eq(text.encode_utf16()))
    };
    assert!(
        framed(0, prefix)
            && framed(parameters.end, separator)
            && units.len() >= parameters.end + separator.len() + suffix.len()
            && framed(units.len() - suffix.len(), suffix),
        "a dynamic function's source without its frame"
    );
    let encoded_len = |text: &[u16]| -> usize {
        text.iter()
            .map(|unit| match unit {
                0..=0x7f => 1,
                0x80..=0x7ff => 2,
                _ => 3,
            })
            .sum()
    };
    let parameter_end = prefix.len() + encoded_len(&units[parameters]);
    let body_start = parameter_end + separator.len();
    let len = source.as_bytes().len();
    let body_end = len - suffix.len();
    if len > opts.max_bytes || u32::try_from(len).is_err() {
        return Err(ParseError::new(
            &SourceText::from_utf8("<Function>", ""),
            ParseErrorKind::OutOfMemory,
            Span::default(),
            "Source exceeds the parse byte limit",
        ));
    }
    let parts = DynamicFunction {
        parameters: Span::new(prefix.len() as u32, parameter_end as u32),
        body: Span::new(body_start as u32, body_end as u32),
        is_async,
        is_generator,
    };
    parse_with(source, opts, Some(parts))
}

fn parse_with(
    source: &SourceText,
    opts: ParseOptions,
    dynamic: Option<DynamicFunction>,
) -> Result<ParsedProgram, ParseError> {
    let depth = opts
        .max_depth
        .min(source.as_bytes().len().saturating_add(1));
    run_deep(depth, opts.native_stack, |stack| {
        parse_inner(source, opts, dynamic, stack)
    })
    .unwrap_or_else(|| {
        Err(ParseError::new(
            source,
            ParseErrorKind::OutOfMemory,
            Span::default(),
            "Could not allocate the parser stack",
        ))
    })
}

fn parse_inner(
    source: &SourceText,
    opts: ParseOptions,
    dynamic: Option<DynamicFunction>,
    stack: &StackLimit,
) -> Result<ParsedProgram, ParseError> {
    // One seed for the whole parse, the checks of RegExp literals included.
    let opts = opts.with_hash_seed(opts.hash_state().seed());
    let parser = parser::Parser::new(source, opts, stack)?;
    let program = match dynamic {
        Some(parts) => parser.dynamic_function(parts)?,
        None => parser.program()?,
    };
    validate::validate(source, opts, &program, stack)?;
    Ok(program)
}
