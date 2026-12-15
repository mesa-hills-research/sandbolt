//! ECMAScript regular expression compiler and backtracking VM.
//!
//! The bytecode format follows QuickJS-ng's `libregexp` and uses native byte order.

#![deny(unsafe_code)]

mod alloc;
mod bytecode;
mod class;
mod compiler;
mod escape;
mod hash;
mod program;
mod vm;

pub use escape::{EscapeError, parse_escape};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct RegExpFlags(pub u16);

impl RegExpFlags {
    pub const GLOBAL: u16 = 1 << 0;
    pub const IGNORECASE: u16 = 1 << 1;
    pub const MULTILINE: u16 = 1 << 2;
    pub const DOTALL: u16 = 1 << 3;
    pub const UNICODE: u16 = 1 << 4;
    pub const STICKY: u16 = 1 << 5;
    pub const INDICES: u16 = 1 << 6;
    pub const NAMED_GROUPS: u16 = 1 << 7;
    pub const UNICODE_SETS: u16 = 1 << 8;

    pub fn contains(self, flag: u16) -> bool {
        (self.0 & flag) != 0
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegExpError {
    Syntax(String),
    OutOfMemory,
    Interrupted,
    StackOverflow,
    InvalidBytecode,
}

/// Resource limits for compilation and execution.
///
/// `check_stack` returns `true` if the requested depth is allowed. Each call
/// releases its charges before returning, including those for its output.
/// The caller accounts for storage it retains after the call.
pub trait RegExpHost {
    fn poll_interrupt(&mut self) -> bool;
    fn charge(&mut self, bytes: usize) -> Result<(), RegExpError>;
    fn release(&mut self, bytes: usize);
    fn check_stack(&mut self, depth_bytes: usize) -> bool;

    /// Returns the seed for hashing group names and class strings. The
    /// compiler requests it once per compilation. A pattern that doesn't
    /// know the seed can't choose names or strings that all collide.
    ///
    /// The default implementation derives a seed from the standard
    /// library's hash keys. On wasm32-unknown-unknown every process gets
    /// the same keys, so the host should supply its own seed.
    fn hash_seed(&mut self) -> u64 {
        hash::random_seed()
    }
}

/// Default unlimited host for standalone tests.
#[derive(Default)]
pub struct UnlimitedRegExpHost;

impl RegExpHost for UnlimitedRegExpHost {
    fn poll_interrupt(&mut self) -> bool {
        false
    }
    fn charge(&mut self, _bytes: usize) -> Result<(), RegExpError> {
        Ok(())
    }
    fn release(&mut self, _bytes: usize) {}
    fn check_stack(&mut self, _depth_bytes: usize) -> bool {
        true
    }
}

/// Input subject string for RegExp execution (code-unit indexed).
#[derive(Debug, Clone, Copy)]
pub enum RegExpInput<'a> {
    Latin1(&'a [u8]),
    Utf16(&'a [u16]),
}

impl<'a> RegExpInput<'a> {
    pub fn len(&self) -> usize {
        match self {
            Self::Latin1(b) => b.len(),
            Self::Utf16(u) => u.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// A compiled RegExp. It contains bytecode in libregexp's format and the
/// executable program lowered from that bytecode for `exec`.
#[derive(Debug, Clone)]
pub struct CompiledRegExp {
    bytecode: Vec<u8>,
    pub flags: RegExpFlags,
    /// Number of captures, including capture zero for the whole match.
    pub capture_count: u16,
    /// Names indexed by capture number. Capture zero has no name.
    pub group_names: Vec<Option<String>>,
    pub(crate) plan: bytecode::CompiledPlan,
}

impl PartialEq for CompiledRegExp {
    fn eq(&self, other: &Self) -> bool {
        self.bytecode == other.bytecode
            && self.flags == other.flags
            && self.capture_count == other.capture_count
            && self.group_names == other.group_names
    }
}

impl Eq for CompiledRegExp {}

/// Capture spans `(start, end)` in code-unit indices (`None` if unmatched).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatchResult {
    pub captures: Vec<Option<(usize, usize)>>,
}

pub(crate) const INLINE_CAPTURES: usize = 16;

/// Capture spans stored inline for common patterns with at most 16 captures.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(
    clippy::large_enum_variant,
    reason = "spans live briefly on the stack, and inline they need no allocation"
)]
pub enum MatchSpans {
    Inline {
        len: u8,
        captures: [Option<(usize, usize)>; INLINE_CAPTURES],
    },
    Heap(Vec<Option<(usize, usize)>>),
}

impl MatchSpans {
    pub(crate) fn single(start: usize, end: usize) -> Self {
        let mut captures = [None; INLINE_CAPTURES];
        captures[0] = Some((start, end));
        Self::Inline { len: 1, captures }
    }

    pub fn as_slice(&self) -> &[Option<(usize, usize)>] {
        match self {
            Self::Inline { len, captures } => &captures[..usize::from(*len)],
            Self::Heap(v) => v,
        }
    }

    pub fn heap_bytes(&self) -> usize {
        match self {
            Self::Inline { .. } => 0,
            Self::Heap(v) => v.capacity() * std::mem::size_of::<Option<(usize, usize)>>(),
        }
    }
}

/// Borrowed capture spans. Capture zero is the whole match.
#[derive(Clone, Copy)]
pub struct CaptureSpans<'a>(&'a [usize]);

impl CaptureSpans<'_> {
    pub fn len(self) -> usize {
        self.0.len() / 2
    }

    pub fn is_empty(self) -> bool {
        self.0.is_empty()
    }

    /// The capture's code-unit range, or `None` if it did not participate.
    pub fn get(self, index: usize) -> Option<(usize, usize)> {
        if index >= self.len() {
            return None;
        }
        let (start, end) = (self.0[2 * index], self.0[2 * index + 1]);
        (start != usize::MAX && end != usize::MAX).then_some((start, end))
    }
}

/// Compile an ECMAScript regular expression pattern.
///
/// Supply UTF-8 in Unicode mode and CESU-8 in legacy mode. Both modes accept
/// encoded lone surrogates. The caller parses and checks the flag string.
pub fn compile(
    pattern: &[u8],
    flags: RegExpFlags,
    host: &mut dyn RegExpHost,
) -> Result<CompiledRegExp, RegExpError> {
    compiler::compile(pattern, flags, host)
}

/// Checks a pattern for ECMAScript early errors as a parser does for a
/// RegExp literal.
///
/// Parses the pattern as [`compile`] does without generating code or
/// building character sets, so a property escape or a class set operation
/// costs no more than its text. Supply the encoding and flags expected by
/// [`compile`].
///
/// A pattern that passes can still exceed this engine's limits during
/// [`compile`]. For example, compilation fails if counted repeats nest more
/// than 255 levels deep, a character class contains 65,535 or more ranges,
/// or the generated code exceeds the size limit.
pub fn check(
    pattern: &[u8],
    flags: RegExpFlags,
    host: &mut dyn RegExpHost,
) -> Result<(), RegExpError> {
    compiler::check(pattern, flags, host)
}

/// Executes a compiled RegExp starting at a code-unit index.
///
/// The caller manages `lastIndex` and must advance it after an empty match
/// when iterating. With `y`, the engine tries only the given starting
/// position.
pub fn exec(
    re: &CompiledRegExp,
    input: RegExpInput<'_>,
    start_index: usize,
    host: &mut dyn RegExpHost,
) -> Result<Option<MatchResult>, RegExpError> {
    vm::exec(re, input, start_index, host)
}

/// Executes a compiled RegExp and returns capture spans inline when
/// possible.
pub fn exec_spans(
    re: &CompiledRegExp,
    input: RegExpInput<'_>,
    start_index: usize,
    host: &mut dyn RegExpHost,
) -> Result<Option<MatchSpans>, RegExpError> {
    vm::exec_spans(re, input, start_index, usize::MAX, host)
}

/// Executes a compiled RegExp and returns only capture 0 as `(start, end)`.
pub fn exec_single(
    re: &CompiledRegExp,
    input: RegExpInput<'_>,
    start_index: usize,
    host: &mut dyn RegExpHost,
) -> Result<Option<(usize, usize)>, RegExpError> {
    vm::exec_single(re, input, start_index, usize::MAX, host)
}

/// Runs [`exec_spans`] with `last_start` as the final possible starting
/// position. This works like retrying a sticky RegExp at each position
/// through `last_start`. Without `g`, `y`, or a loop over starting
/// positions, the engine tries only `start_index`.
pub fn exec_spans_within(
    re: &CompiledRegExp,
    input: RegExpInput<'_>,
    start_index: usize,
    last_start: usize,
    host: &mut dyn RegExpHost,
) -> Result<Option<MatchSpans>, RegExpError> {
    vm::exec_spans(re, input, start_index, last_start, host)
}

/// Runs [`exec_single`] with `last_start` as the final possible starting
/// position.
pub fn exec_single_within(
    re: &CompiledRegExp,
    input: RegExpInput<'_>,
    start_index: usize,
    last_start: usize,
    host: &mut dyn RegExpHost,
) -> Result<Option<(usize, usize)>, RegExpError> {
    vm::exec_single(re, input, start_index, last_start, host)
}

/// Like [`exec_spans_within`], but reads the captures in place on success
/// without copying them into an owned result.
pub fn visit_spans_within<R>(
    re: &CompiledRegExp,
    input: RegExpInput<'_>,
    start_index: usize,
    last_start: usize,
    host: &mut dyn RegExpHost,
    visit: impl FnOnce(CaptureSpans<'_>) -> R,
) -> Result<Option<R>, RegExpError> {
    vm::visit_spans(re, input, start_index, last_start, host, visit)
}

/// Validate the header, instructions, branch targets, and group-name records.
pub fn check_bytecode(bytecode: &[u8]) -> Result<(), RegExpError> {
    bytecode::validate(bytecode, &mut alloc::Budget::new(&mut UnlimitedRegExpHost)).map(|_| ())
}

impl CompiledRegExp {
    /// Whether this is a literal search and `text` is the whole literal.
    pub fn matches_literal(&self, text: RegExpInput<'_>) -> bool {
        match (self.plan.fast, text) {
            (bytecode::FastMatch::LiteralLatin1 { bytes, len, .. }, RegExpInput::Latin1(text)) => {
                text == &bytes[..usize::from(len)]
            }
            (bytecode::FastMatch::LiteralLatin1 { bytes, len, .. }, RegExpInput::Utf16(text)) => {
                text.len() == usize::from(len)
                    && text.iter().zip(bytes).all(|(&a, b)| a == u16::from(b))
            }
            (bytecode::FastMatch::LiteralUtf16 { units, len, .. }, RegExpInput::Utf16(text)) => {
                text == &units[..usize::from(len)]
            }
            _ => false,
        }
    }

    /// Read the captures and flags from previously compiled bytecode.
    pub fn from_bytecode(
        bytecode: Vec<u8>,
        host: &mut dyn RegExpHost,
    ) -> Result<Self, RegExpError> {
        let mut budget = alloc::Budget::new(host);
        let header = bytecode::validate(&bytecode, &mut budget)?;
        let group_names = compiler::collect_names(&header, &mut budget)?;
        let flags = header.flags;
        let capture_count = header.captures as u16;
        let plan = bytecode::CompiledPlan::from_validated(&header, &mut budget)?;
        Ok(Self {
            bytecode,
            flags,
            capture_count,
            group_names,
            plan,
        })
    }

    /// The bytecode, in libregexp's format, as script images store it.
    pub fn bytecode(&self) -> &[u8] {
        &self.bytecode
    }

    /// The heap memory this RegExp holds, for its owner to account for.
    pub fn heap_bytes(&self) -> usize {
        self.bytecode.capacity()
            + self.group_names.capacity() * std::mem::size_of::<Option<String>>()
            + self
                .group_names
                .iter()
                .flatten()
                .map(String::capacity)
                .sum::<usize>()
            + self.plan.program.heap_bytes()
    }
}

fn canonicalize(c: u32, unicode: bool) -> u32 {
    if c < 128 {
        let byte = c as u8;
        u32::from(if unicode {
            byte.to_ascii_lowercase()
        } else {
            byte.to_ascii_uppercase()
        })
    } else {
        sandbolt_unicode::canonicalize(c, unicode) as u32
    }
}
