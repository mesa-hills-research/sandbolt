use crate::gc::{Trace, Tracer};

use super::*;

const LAST_PAREN: usize = 10;
type Span = (u32, u32);

/// Annex B exposes the whole match, captures 1 to 9, and the final capture.
/// The input setter changes what `input` returns without moving these spans.
#[derive(Debug)]
pub(crate) struct LegacyRegExpState {
    subject: Value,
    input_override: Value,
    spans: [Span; LAST_PAREN + 1],
    last: usize,
}

impl LegacyRegExpState {
    pub(crate) const fn new() -> Self {
        Self {
            subject: Value::UNDEFINED,
            input_override: Value::UNDEFINED,
            spans: [(0, 0); LAST_PAREN + 1],
            last: 0,
        }
    }

    fn record(&mut self, count: usize, mut capture: impl FnMut(usize) -> Option<(usize, usize)>) {
        fn compact(span: Option<(usize, usize)>) -> Span {
            span.map_or((0, 0), |(start, end)| (start as u32, end as u32))
        }
        let last = count - 1;
        for (i, slot) in self.spans[..count.min(LAST_PAREN)].iter_mut().enumerate() {
            *slot = compact(capture(i));
        }
        if last >= LAST_PAREN {
            self.spans[LAST_PAREN] = compact(capture(last));
        }
        self.last = last.min(LAST_PAREN);
    }
}

impl Trace for LegacyRegExpState {
    fn trace(&self, tracer: &Tracer<'_>) {
        self.subject.trace(tracer);
        self.input_override.trace(tracer);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Update {
    Record,
    Invalidate,
    Ignore,
}

impl Update {
    #[inline]
    pub(super) fn for_receiver(ctx: &ExecCtx<'_, '_>, object: &JsObject) -> Self {
        let ObjectData::RegExp(data) = &object.data else {
            unreachable!()
        };
        if data.realm != ctx.realm_id() {
            Self::Ignore
        } else if object.flags.contains(ObjectFlags::REGEXP_LEGACY) {
            Self::Record
        } else {
            Self::Invalidate
        }
    }

    fn state<'a>(
        self,
        ctx: &'a mut ExecCtx<'_, '_>,
        input: StrId,
    ) -> Option<&'a mut LegacyRegExpState> {
        if self == Self::Ignore {
            return None;
        }
        let state = state_mut(ctx);
        state.input_override = Value::UNDEFINED;
        state.subject = if self == Self::Record {
            Value::string(input)
        } else {
            Value::NULL
        };
        (self == Self::Record).then_some(state)
    }

    #[inline]
    pub(super) fn single(self, ctx: &mut ExecCtx<'_, '_>, input: StrId, start: usize, end: usize) {
        if let Some(state) = self.state(ctx, input) {
            state.spans[0] = (start as u32, end as u32);
            state.last = 0;
        }
    }

    #[inline]
    pub(super) fn spans(
        self,
        ctx: &mut ExecCtx<'_, '_>,
        input: StrId,
        captures: &[Option<(usize, usize)>],
    ) {
        if let Some(state) = self.state(ctx, input) {
            state.record(captures.len(), |i| captures[i]);
        }
    }
}

/// Matches without reserving an owned result for captures only the statics use.
pub(super) fn exec(
    ctx: &mut ExecCtx<'_, '_>,
    program: &CompiledRegExp,
    input: StrId,
    start: usize,
    last: usize,
) -> JsResult<Option<(usize, usize)>> {
    let realm = ctx.realm_id();
    let (result, hit_limit) = {
        let rt = &mut *ctx.runtime;
        let subject = flat_regexp_input(&rt.heap.strings, input);
        let realms = &mut rt.heap.realms;
        let mut host = DirectHost {
            vm: &mut rt.vm,
            ledger: &rt.heap.ledger,
            hit_limit: false,
        };
        let result = sandbolt_regexp::visit_spans_within(
            program,
            subject,
            start,
            last,
            &mut host,
            |spans| {
                let found = spans.get(0)?;
                let state = &mut realms.write(realm).unwrap().legacy_regexp;
                state.subject = Value::string(input);
                state.input_override = Value::UNDEFINED;
                state.record(spans.len(), |i| spans.get(i));
                Some(found)
            },
        );
        (result, host.hit_limit)
    };
    match result {
        Err(RegExpError::OutOfMemory) if hit_limit => retry(ctx, program, input, start, last),
        other => other.map(Option::flatten).map_err(|e| re_error(ctx, e)),
    }
}

#[cold]
fn retry(
    ctx: &mut ExecCtx<'_, '_>,
    program: &CompiledRegExp,
    input: StrId,
    start: usize,
    last: usize,
) -> JsResult<Option<(usize, usize)>> {
    ctx.collect_or_stop()?;
    let copied = units(ctx, Value::string(input))?;
    let mut pending = LegacyRegExpState::new();
    let found = sandbolt_regexp::visit_spans_within(
        program,
        RegExpInput::Utf16(&copied),
        start,
        last,
        &mut Host(ctx),
        |spans| {
            let found = spans.get(0)?;
            pending.subject = Value::string(input);
            pending.record(spans.len(), |i| spans.get(i));
            Some(found)
        },
    )
    .map(Option::flatten)
    .map_err(|e| re_error(ctx, e))?;
    if found.is_some() {
        *state_mut(ctx) = pending;
    }
    Ok(found)
}

fn state_mut<'a>(ctx: &'a mut ExecCtx<'_, '_>) -> &'a mut LegacyRegExpState {
    let realm = ctx.realm_id();
    &mut ctx.runtime.heap.realms.write(realm).unwrap().legacy_regexp
}

#[derive(Clone, Copy)]
enum Property {
    Input,
    LastMatch,
    LastParen,
    LeftContext,
    RightContext,
    Capture(usize),
}

const PROPERTIES: [(&str, &str, Property); 19] = {
    use Property::*;
    [
        ("input", "get input", Input),
        ("$_", "get $_", Input),
        ("lastMatch", "get lastMatch", LastMatch),
        ("$&", "get $&", LastMatch),
        ("lastParen", "get lastParen", LastParen),
        ("$+", "get $+", LastParen),
        ("leftContext", "get leftContext", LeftContext),
        ("$`", "get $`", LeftContext),
        ("rightContext", "get rightContext", RightContext),
        ("$'", "get $'", RightContext),
        ("$1", "get $1", Capture(1)),
        ("$2", "get $2", Capture(2)),
        ("$3", "get $3", Capture(3)),
        ("$4", "get $4", Capture(4)),
        ("$5", "get $5", Capture(5)),
        ("$6", "get $6", Capture(6)),
        ("$7", "get $7", Capture(7)),
        ("$8", "get $8", Capture(8)),
        ("$9", "get $9", Capture(9)),
    ]
};

pub(super) const FIRST: u16 = 23;
const SET_INPUT: u16 = FIRST + PROPERTIES.len() as u16;
pub(super) const LAST: u16 = SET_INPUT + 1;

pub(super) fn install<'s>(ctx: &mut ExecCtx<'_, 's>, ctor: Handle<'s>) -> JsResult<()> {
    for (i, (name, getter, _)) in PROPERTIES.iter().enumerate() {
        let key = ctx.intern_str(name)?;
        let setter = match i {
            0 => Some((NativeFnId(REGEXP.0 + SET_INPUT), "set input")),
            1 => Some((NativeFnId(REGEXP.0 + LAST), "set $_")),
            _ => None,
        };
        super::super::super::install_accessor(
            ctx,
            ctor,
            key,
            Some((NativeFnId(REGEXP.0 + FIRST + i as u16), getter)),
            setter,
            true,
        )?;
    }
    Ok(())
}

pub(super) fn access<'s>(
    op: u16,
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    if ctx.get(this) != Value::object(ctx.realm().regexp_ctor) {
        return Err(ctx.throw_type_error("expected the intrinsic RegExp constructor"));
    }
    if op >= SET_INPUT {
        let value = arg(ctx, args, 0)?;
        let value = to_string(ctx, value)?;
        state_mut(ctx).input_override = ctx.get(value);
        return Ok(Value::UNDEFINED);
    }
    let property = PROPERTIES[usize::from(op - FIRST)].2;
    let state = &ctx.realm().legacy_regexp;
    if matches!(property, Property::Input) && state.input_override != Value::UNDEFINED {
        return Ok(state.input_override);
    }
    let Some(input) = as_string(state.subject) else {
        return if state.subject == Value::NULL {
            Err(ctx.throw_type_error("legacy RegExp state is unavailable"))
        } else {
            let empty = ctx.new_string("")?;
            Ok(ctx.get(empty))
        };
    };
    let (start, end) = state.spans[0];
    let span = match property {
        Property::Input => return Ok(state.subject),
        Property::LastMatch => (start, end),
        Property::LeftContext => (0, start),
        Property::RightContext => (end, ctx.heap().string(input).len()),
        Property::LastParen if state.last != 0 => state.spans[state.last],
        Property::Capture(i) if i <= state.last => state.spans[i],
        _ => (0, 0),
    };
    let id = ctx.allocate(|rt| substring(&mut rt.heap, input, span.0 as usize, span.1 as usize))?;
    Ok(Value::string(id))
}

#[cfg(test)]
mod tests {
    use crate::{EngineLimits, Runtime};

    use super::*;

    #[test]
    fn collecting_and_retrying_keeps_the_borrowed_match() {
        let mut runtime = Runtime::new(EngineLimits {
            heap_bytes: 300_000,
            ..EngineLimits::default()
        })
        .unwrap();
        let realm = runtime.default_realm();
        runtime.install_builtins(realm).unwrap();
        runtime.with_scope(realm, |ctx| {
            let source = ctx.new_string("^((a|aa)*)b$").unwrap();
            let flags = ctx.root(Value::UNDEFINED).unwrap();
            let program = compile(ctx, source, flags).unwrap();
            let subject = ctx.new_string(&("a".repeat(1024) + "b")).unwrap();
            let input = string_id(ctx.get(subject));
            ctx.with_scope(|ctx| ctx.new_string(&"x".repeat(160_000)).map(|_| ()))
                .unwrap();
            let before = ctx.heap().collection_count();
            assert_eq!(
                exec(ctx, &program.compiled, input, 0, usize::MAX),
                Ok(Some((0, 1025)))
            );
            assert!(ctx.heap().collection_count() > before);
            assert_eq!(ctx.realm().legacy_regexp.spans[1], (0, 1024));
        });
    }
}
