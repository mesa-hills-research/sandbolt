//! Native implementations of RegExp methods for expressions that scripts
//! can't distinguish from the built-ins. They run the matcher on the flat
//! subject and build only what the caller sees. Scripts can't observe the
//! intermediate property reads, calls, result arrays, or copies specified
//! by the algorithms, so these methods skip them.

use super::*;
use crate::string::UnitBuffer;
use std::ops::RangeInclusive;

const UNMATCHED: usize = usize::MAX;
const COPY_POLL_CHUNK: usize = 1 << 16;
const INLINE_SPANS: usize = 16;

/// Most operations collect only a few spans. Keep them on the stack until a
/// longer search or a pattern with more captures needs room on the heap.
enum SpanBuffer {
    Inline {
        len: usize,
        spans: [usize; INLINE_SPANS],
    },
    Heap(TrackedVec<usize>),
}

impl SpanBuffer {
    fn new() -> Self {
        Self::Inline {
            len: 0,
            spans: [0; INLINE_SPANS],
        }
    }

    fn as_slice(&self) -> &[usize] {
        match self {
            Self::Inline { len, spans } => &spans[..*len],
            Self::Heap(spans) => spans,
        }
    }

    fn clear(&mut self) {
        match self {
            Self::Inline { len, .. } => *len = 0,
            Self::Heap(spans) => spans.clear(),
        }
    }

    fn extend(
        &mut self,
        ctx: &mut ExecCtx<'_, '_>,
        count: usize,
        values: impl IntoIterator<Item = usize>,
    ) -> JsResult<()> {
        if let Self::Inline { len, spans } = self {
            let end = *len + count;
            if end <= INLINE_SPANS {
                for (slot, value) in spans[*len..end].iter_mut().zip(values) {
                    *slot = value;
                }
                *len = end;
                return Ok(());
            }
            let mut heap = TrackedVec::new();
            ctx.allocate(|rt| heap.try_reserve(&rt.heap.ledger, end))?;
            heap.extend_from_slice_reserved(&spans[..*len]);
            *self = Self::Heap(heap);
        }
        let Self::Heap(heap) = self else {
            unreachable!()
        };
        if count > heap.capacity() - heap.len() {
            ctx.allocate(|rt| heap.try_reserve(&rt.heap.ledger, count))?;
        }
        for value in values {
            heap.push_reserved(value);
        }
        Ok(())
    }
}

/// Checks whether `value` is a RegExp from this realm for which scripts
/// can't observe the intermediate steps, as in QuickJS-ng's
/// `js_is_standard_regexp`. The shape must match a new RegExp with
/// %RegExp.prototype% as its prototype and `lastIndex` as its only own
/// property. The value of `lastIndex` must be numeric so reading it calls
/// nothing. Neither %RegExp.prototype% nor %RegExp% may have been written
/// to since the realm was created.
pub(super) fn plain(ctx: &ExecCtx<'_, '_>, value: Value) -> Option<ObjId> {
    let id = value.as_object()?;
    let realm = ctx.realm();
    let object = ctx.heap().object(id);
    (realm.std_regexp_intact
        && Some(object.shape) == realm.regexp_shape
        && matches!(object.data, ObjectData::RegExp(_))
        && matches!(
            object.props()[0].decode(),
            ValueKind::Int32(_) | ValueKind::Float64(_)
        ))
    .then_some(id)
}

fn program(ctx: &ExecCtx<'_, '_>, id: ObjId) -> Arc<RegExpProgram> {
    Arc::clone(&regexp_data(ctx, id).program)
}

/// `ToLength(lastIndex)` of a plain RegExp, which holds a number.
fn last_index(ctx: &ExecCtx<'_, '_>, id: ObjId) -> u64 {
    match ctx.heap().object(id).props()[0].decode() {
        ValueKind::Int32(n) => n.max(0) as u64,
        ValueKind::Float64(f) if f > 0.0 => f.min(9_007_199_254_740_991.0) as u64,
        _ => 0,
    }
}

fn store_last_index(ctx: &mut ExecCtx<'_, '_>, id: ObjId, index: usize) {
    let value = i32::try_from(index).map_or(Value::number(index as f64), Value::int32);
    ctx.runtime.heap.objects.write(id).unwrap().props_mut()[0] = value;
}

fn flat<'s>(ctx: &mut ExecCtx<'_, 's>, s: Handle<'s>) -> JsResult<(StrId, usize)> {
    let id = string_id(ctx.get(s));
    if matches!(ctx.heap().string(id), JsString::Rope { .. }) {
        ctx.flatten_string(s)?;
    }
    Ok((id, ctx.heap().string(id).len() as usize))
}

/// `AdvanceStringIndex` on the flat string `input`.
fn advance_flat(ctx: &ExecCtx<'_, '_>, input: StrId, index: usize, unicode: bool) -> usize {
    match flat_regexp_input(&ctx.heap().strings, input) {
        RegExpInput::Utf16(units) if unicode => advance(units, index, true),
        _ => index + 1,
    }
}

/// Runs the matcher when the caller only needs capture zero.
fn exec_span(
    ctx: &mut ExecCtx<'_, '_>,
    program: &CompiledRegExp,
    input: StrId,
    start: usize,
    last: usize,
    legacy: legacy::Update,
) -> JsResult<Option<(usize, usize)>> {
    if program.capture_count > 1 && legacy == legacy::Update::Record {
        return legacy::exec(ctx, program, input, start, last);
    }
    let found = exec_single_match(ctx, program, input, start, last)?;
    if let Some((start, end)) = found {
        legacy.single(ctx, input, start, end);
    }
    Ok(found)
}

/// Runs `program` within `bounds` and adds the match to `out`.
/// With `captures`, it also adds every capture to `out`.
fn find(
    ctx: &mut ExecCtx<'_, '_>,
    program: &CompiledRegExp,
    input: StrId,
    bounds: RangeInclusive<usize>,
    captures: bool,
    legacy: legacy::Update,
    out: &mut SpanBuffer,
) -> JsResult<Option<(usize, usize)>> {
    let (start, last) = bounds.into_inner();
    if !captures {
        let Some((s, e)) = exec_span(ctx, program, input, start, last, legacy)? else {
            return Ok(None);
        };
        out.extend(ctx, 2, [s, e])?;
        return Ok(Some((s, e)));
    }
    let Some(spans) = exec_spans_match(ctx, program, input, start, last)? else {
        return Ok(None);
    };
    let spans = spans.as_slice();
    out.extend(
        ctx,
        spans.len() * 2,
        spans.iter().flat_map(|span| {
            let (s, e) = span.unwrap_or((UNMATCHED, UNMATCHED));
            [s, e]
        }),
    )?;
    if spans[0].is_some() {
        legacy.spans(ctx, input, spans);
    }
    Ok(spans[0])
}

/// Collects matches for `RegExp.prototype[Symbol.replace]` and
/// `[Symbol.match]`. With `global` set, collects all matches. Otherwise
/// takes only the first. Each match uses `width` entries in `spans`. The
/// final `lastIndex` is the same as after the methods' `exec` loop.
struct Matches {
    spans: SpanBuffer,
    width: usize,
}

impl Matches {
    fn count(&self) -> usize {
        self.spans.as_slice().len() / self.width
    }

    fn get(&self, index: usize) -> &[usize] {
        &self.spans.as_slice()[index * self.width..(index + 1) * self.width]
    }
}

fn collect(
    ctx: &mut ExecCtx<'_, '_>,
    id: ObjId,
    program: &CompiledRegExp,
    input: StrId,
    len: usize,
    captures: bool,
) -> JsResult<Matches> {
    let flags = program.flags;
    let global = flags.contains(F::GLOBAL);
    let update = flags.contains(F::GLOBAL | F::STICKY);
    let unicode = flags.contains(F::UNICODE | F::UNICODE_SETS);
    let captures = captures && program.capture_count > 1;
    let width = if captures {
        usize::from(program.capture_count) * 2
    } else {
        2
    };
    let mut spans = SpanBuffer::new();
    let legacy = legacy::Update::for_receiver(ctx, ctx.heap().object(id));
    let mut index = if !global && update {
        usize::try_from(last_index(ctx, id)).unwrap_or(usize::MAX)
    } else {
        0
    };
    // No script runs while these matches are collected. Store the final index
    // on exit, including when a scan or allocation stops the loop early.
    let mut last = global.then_some(0);
    let only_whole_match = global && program.capture_count == 1;
    let mut last_match = None;
    let result = (|| {
        loop {
            ctx.check_interrupt()?;
            let found = if index > len {
                None
            } else if only_whole_match {
                let found = exec_single_match(ctx, program, input, index, usize::MAX)?;
                if let Some((start, end)) = found {
                    last_match = found;
                    spans.extend(ctx, 2, [start, end])?;
                }
                found
            } else {
                find(
                    ctx,
                    program,
                    input,
                    index..=usize::MAX,
                    captures,
                    legacy,
                    &mut spans,
                )?
            };
            let Some((start, end)) = found else {
                last = update.then_some(0);
                break;
            };
            if !global {
                last = update.then_some(end);
                break;
            }
            index = if start == end {
                advance_flat(ctx, input, end, unicode)
            } else {
                end
            };
            last = Some(index);
        }
        Ok(())
    })();
    if let Some(last) = last {
        store_last_index(ctx, id, last);
    }
    if let Some((start, end)) = last_match {
        legacy.single(ctx, input, start, end);
    }
    result?;
    Ok(Matches { spans, width })
}

fn push_units(
    ctx: &mut ExecCtx<'_, '_>,
    out: &mut UnitBuffer,
    input: StrId,
    range: std::ops::Range<usize>,
) -> JsResult<()> {
    let mut at = range.start;
    while at < range.end {
        let end = range.end.min(at.saturating_add(COPY_POLL_CHUNK));
        if at != range.start {
            ctx.check_interrupt()?;
        }
        if end - at > MAX_STRING_LEN - out.len() {
            return Err(ctx.throw_string_length());
        }
        let wide = matches!(
            flat_regexp_input(&ctx.heap().strings, input),
            RegExpInput::Utf16(units) if units[at..end].iter().any(|&u| u > 0xff)
        );
        ctx.allocate(|rt| out.reserve(&rt.heap.ledger, end - at, wide))?;
        match flat_regexp_input(&ctx.heap().strings, input) {
            RegExpInput::Latin1(bytes) => out.push_latin1_reserved(&bytes[at..end]),
            RegExpInput::Utf16(units) => out.push_utf16_reserved(&units[at..end]),
        }
        at = end;
    }
    Ok(())
}

fn push_unit(ctx: &mut ExecCtx<'_, '_>, out: &mut UnitBuffer, unit: u16) -> JsResult<()> {
    if out.len() >= MAX_STRING_LEN {
        return Err(ctx.throw_string_length());
    }
    ctx.allocate(|rt| out.reserve(&rt.heap.ledger, 1, unit > 0xff))?;
    out.push_reserved(unit);
    Ok(())
}

fn push_template(
    ctx: &mut ExecCtx<'_, '_>,
    out: &mut UnitBuffer,
    template: &[u16],
) -> JsResult<()> {
    if template.len() > MAX_STRING_LEN - out.len() {
        return Err(ctx.throw_string_length());
    }
    let wide = template.iter().any(|&u| u > 0xff);
    ctx.allocate(|rt| out.reserve(&rt.heap.ledger, template.len(), wide))?;
    out.push_utf16_reserved(template);
    Ok(())
}

/// Appends `GetSubstitution` of `template` for the match `spans` of `input`,
/// as `Substitution::append` does for a RegExp without named groups.
fn substitute(
    ctx: &mut ExecCtx<'_, '_>,
    out: &mut UnitBuffer,
    template: &[u16],
    input: StrId,
    len: usize,
    spans: &[usize],
) -> JsResult<()> {
    let (position, end) = (spans[0], spans[1]);
    let captures = spans.len() / 2 - 1;
    let mut pos = 0;
    while pos < template.len() {
        ctx.check_interrupt()?;
        let tail = &template[pos..];
        let prefix = tail.iter().position(|&u| u == 36).unwrap_or(tail.len());
        push_template(ctx, out, &tail[..prefix])?;
        pos += prefix;
        let tail = &tail[prefix..];
        if tail.is_empty() {
            break;
        }
        match tail.get(1).copied() {
            Some(36) => {
                push_unit(ctx, out, 36)?;
                pos += 2;
            }
            Some(38) => {
                push_units(ctx, out, input, position..end)?;
                pos += 2;
            }
            Some(96) => {
                push_units(ctx, out, input, 0..position)?;
                pos += 2;
            }
            Some(39) => {
                push_units(ctx, out, input, end.min(len)..len)?;
                pos += 2;
            }
            Some(first @ 48..=57) => {
                let one = usize::from(first - 48);
                let (index, consumed) = match tail.get(2).copied() {
                    Some(second @ 48..=57) if one * 10 + usize::from(second - 48) <= captures => {
                        (one * 10 + usize::from(second - 48), 3)
                    }
                    _ => (one, 2),
                };
                if index != 0 && index <= captures {
                    let (s, e) = (spans[index * 2], spans[index * 2 + 1]);
                    if s != UNMATCHED {
                        push_units(ctx, out, input, s..e)?;
                    }
                    pos += consumed;
                } else {
                    push_unit(ctx, out, 36)?;
                    pos += 1;
                }
            }
            _ => {
                push_unit(ctx, out, 36)?;
                pos += 1;
            }
        }
    }
    Ok(())
}

/// Whether `GetSubstitution` of `template` reads a capture.
fn reads_captures(template: &[u16]) -> bool {
    template
        .windows(2)
        .any(|pair| pair[0] == 36 && (48..=57).contains(&pair[1]))
}

/// `RegExp.prototype[Symbol.replace]` for a plain RegExp `id` without named
/// groups, after the replace value's conversion. A replacement function is
/// called once all matches are found, as the spec's order has it.
pub(super) fn replace<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    id: ObjId,
    s: Handle<'s>,
    replace: Handle<'s>,
    template: Option<&[u16]>,
) -> JsResult<Value> {
    let program = program(ctx, id);
    let (input, len) = flat(ctx, s)?;
    let (subject, function) = (ctx.get(s), ctx.get(replace));
    let captures = template.is_none_or(reads_captures);
    let matches = collect(ctx, id, &program.compiled, input, len, captures)?;
    if matches.count() == 0 {
        return Ok(ctx.get(s));
    }
    let mut out = UnitBuffer::default();
    let mut next = 0;
    for i in 0..matches.count() {
        ctx.check_interrupt()?;
        let spans = matches.get(i);
        let (position, end) = (spans[0], spans[1]);
        push_units(ctx, &mut out, input, next..position)?;
        match template {
            Some([]) => (),
            Some(template) => substitute(ctx, &mut out, template, input, len, spans)?,
            None => {
                ctx.with_scope(|ctx| {
                    let s = ctx.root(subject)?;
                    let mut args = TrackedVec::new();
                    for (i, pair) in spans.chunks_exact(2).enumerate() {
                        super::poll_captures(ctx, i)?;
                        let value = if pair[0] == UNMATCHED {
                            ctx.root(Value::UNDEFINED)?
                        } else {
                            ctx.string_slice(s, pair[0], pair[1])?
                        };
                        append_handle(ctx, &mut args, value)?;
                    }
                    let position = ctx.root(Value::int32(position as i32))?;
                    append_handle(ctx, &mut args, position)?;
                    append_handle(ctx, &mut args, s)?;
                    let f = ctx.root(function)?;
                    let this = ctx.root(Value::UNDEFINED)?;
                    let part = call_with(ctx, f, this, &args)?;
                    let part = ctx.root(part)?;
                    let part = to_string(ctx, part)?;
                    ctx.flatten_string(part)?;
                    // The part stays rooted in this scope while it is copied.
                    let part = string_id(ctx.get(part));
                    let part_len = ctx.heap().string(part).len() as usize;
                    push_units(ctx, &mut out, part, 0..part_len)
                })?;
            }
        }
        next = end;
    }
    push_units(ctx, &mut out, input, next.min(len)..len)?;
    let result = ctx.new_string_from_units(out)?;
    Ok(ctx.get(result))
}

/// `RegExp.prototype[Symbol.match]` for a plain RegExp `id` with the global flag.
pub(super) fn match_all_strings<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    id: ObjId,
    s: Handle<'s>,
) -> JsResult<Value> {
    let program = program(ctx, id);
    let (input, len) = flat(ctx, s)?;
    let matches = collect(ctx, id, &program.compiled, input, len, false)?;
    if matches.count() == 0 {
        return Ok(Value::NULL);
    }
    let subject = ctx.get(s);
    let array = ctx.new_array()?;
    let array_id = ctx.get(array).as_object().unwrap();
    for i in 0..matches.count() {
        let spans = matches.get(i);
        ctx.with_scope(|ctx| {
            let s = ctx.root(subject)?;
            let value = ctx.string_slice(s, spans[0], spans[1])?;
            push_element(ctx, array_id, ctx.get(value))
        })?;
    }
    Ok(ctx.get(array))
}

/// The leftmost match that starts at or after `from` and before the end of the
/// input, with its spans in `out`, as the sticky splitter of
/// `RegExp.prototype[Symbol.split]` finds it trying one position after another.
fn search(
    ctx: &mut ExecCtx<'_, '_>,
    program: &CompiledRegExp,
    input: StrId,
    len: usize,
    from: usize,
    out: &mut SpanBuffer,
) -> JsResult<Option<(usize, usize)>> {
    let captures = program.capture_count > 1;
    let last = len - 1;
    if !program.flags.contains(F::STICKY) {
        return find(
            ctx,
            program,
            input,
            from..=last,
            captures,
            legacy::Update::Record,
            out,
        );
    }
    let unicode = program.flags.contains(F::UNICODE | F::UNICODE_SETS);
    let mut at = from;
    while at < len {
        if let Some(found) = find(
            ctx,
            program,
            input,
            at..=at,
            captures,
            legacy::Update::Record,
            out,
        )? {
            return Ok(Some(found));
        }
        ctx.check_interrupt()?;
        at = advance_flat(ctx, input, at, unicode);
    }
    Ok(None)
}

/// Implements `RegExp.prototype[Symbol.split]` for a plain RegExp `id` and
/// a non-object `limit`. The specified splitter would try the pattern with
/// the sticky flag at each position in turn, so searching for the next
/// match gives the same splits.
pub(super) fn split<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    id: ObjId,
    s: Handle<'s>,
    limit: Handle<'s>,
) -> JsResult<Value> {
    let program = program(ctx, id);
    let compiled = &program.compiled;
    let unicode = compiled.flags.contains(F::UNICODE | F::UNICODE_SETS);
    let result = ctx.new_array()?;
    let array = ctx.get(result).as_object().unwrap();
    let limit = if ctx.get(limit) == Value::UNDEFINED {
        u32::MAX
    } else {
        to_uint32(ctx, limit)?
    } as usize;
    if limit == 0 {
        return Ok(ctx.get(result));
    }
    let (input, size) = flat(ctx, s)?;
    let subject = ctx.get(s);
    let mut spans = SpanBuffer::new();
    if size == 0 {
        let captures = compiled.capture_count > 1;
        if find(
            ctx,
            compiled,
            input,
            0..=0,
            captures,
            legacy::Update::Record,
            &mut spans,
        )?
        .is_none()
        {
            push_element(ctx, array, ctx.get(s))?;
        }
        return Ok(ctx.get(result));
    }
    let mut pieces = 0;
    let mut p = 0;
    let mut q = 0;
    while q < size {
        ctx.check_interrupt()?;
        spans.clear();
        let Some((start, end)) = search(ctx, compiled, input, size, q, &mut spans)? else {
            break;
        };
        let e = end.min(size);
        if e == p {
            q = advance_flat(ctx, input, start, unicode);
            continue;
        }
        ctx.with_scope(|ctx| {
            let s = ctx.root(subject)?;
            let piece = ctx.string_slice(s, p, start)?;
            push_element(ctx, array, ctx.get(piece))
        })?;
        pieces += 1;
        if pieces == limit {
            return Ok(ctx.get(result));
        }
        p = e;
        for (i, pair) in spans.as_slice()[2..].chunks_exact(2).enumerate() {
            super::poll_captures(ctx, i + 1)?;
            ctx.with_scope(|ctx| {
                let value = if pair[0] == UNMATCHED {
                    Value::UNDEFINED
                } else {
                    let s = ctx.root(subject)?;
                    let capture = ctx.string_slice(s, pair[0], pair[1])?;
                    ctx.get(capture)
                };
                push_element(ctx, array, value)
            })?;
            pieces += 1;
            if pieces == limit {
                return Ok(ctx.get(result));
            }
        }
        q = p;
    }
    ctx.with_scope(|ctx| {
        let s = ctx.root(subject)?;
        let piece = ctx.string_slice(s, p, size)?;
        push_element(ctx, array, ctx.get(piece))
    })?;
    Ok(ctx.get(result))
}

/// `RegExp.prototype[Symbol.search]` for a plain RegExp `id`. The spec's steps
/// set `lastIndex` to zero for the exec and back afterwards.
pub(super) fn search_index<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    id: ObjId,
    s: Handle<'s>,
) -> JsResult<Value> {
    let program = program(ctx, id);
    let (input, _) = flat(ctx, s)?;
    let previous = ctx.heap().object(id).props()[0];
    if previous != Value::int32(0) && previous != Value::number(0.0) {
        store_last_index(ctx, id, 0);
    }
    ctx.check_interrupt()?;
    let legacy = legacy::Update::for_receiver(ctx, ctx.heap().object(id));
    let found = exec_span(ctx, &program.compiled, input, 0, usize::MAX, legacy)?;
    ctx.runtime.heap.objects.write(id).unwrap().props_mut()[0] = previous;
    Ok(match found {
        Some((start, _)) => Value::int32(start as i32),
        None => Value::int32(-1),
    })
}

/// Implements `RegExp.prototype.test` for a plain RegExp `id` by running
/// `exec` without constructing its result array.
pub(super) fn test<'s>(ctx: &mut ExecCtx<'_, 's>, id: ObjId, s: Handle<'s>) -> JsResult<bool> {
    let program = program(ctx, id);
    let (input, len) = flat(ctx, s)?;
    let update = program.compiled.flags.contains(F::GLOBAL | F::STICKY);
    let start = if update { last_index(ctx, id) } else { 0 };
    if start > len as u64 {
        store_last_index(ctx, id, 0);
        return Ok(false);
    }
    ctx.check_interrupt()?;
    let legacy = legacy::Update::for_receiver(ctx, ctx.heap().object(id));
    let found = exec_span(
        ctx,
        &program.compiled,
        input,
        start as usize,
        usize::MAX,
        legacy,
    )?;
    if update {
        store_last_index(ctx, id, found.map_or(0, |(_, end)| end));
    }
    Ok(found.is_some())
}

/// Appends `value` to the fast array `array`, which only the caller holds.
fn push_element(ctx: &mut ExecCtx<'_, '_>, array: ObjId, value: Value) -> JsResult<()> {
    ctx.allocate(|rt| {
        let heap = &mut rt.heap;
        let ObjectData::Array(data) = &mut heap.objects.write(array).unwrap().data else {
            unreachable!()
        };
        data.elements.try_reserve(&heap.ledger, 1)
    })?;
    let ObjectData::Array(data) = &mut ctx.runtime.heap.objects.write(array).unwrap().data else {
        unreachable!()
    };
    data.elements.push_reserved(value);
    data.length += 1;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use crate::{Abrupt, EngineLimits, Runtime};

    use super::*;

    #[test]
    fn collected_matches_store_last_index_on_interrupt() {
        let mut runtime = Runtime::new(EngineLimits::default()).unwrap();
        let realm = runtime.default_realm();
        runtime.install_builtins(realm).unwrap();
        runtime.with_scope(realm, |ctx| {
            let pattern = ctx.new_string("b").unwrap();
            let flags = ctx.new_string("g").unwrap();
            let re = create(ctx, pattern, flags).unwrap();
            ctx.root(re).unwrap();
            let id = re.as_object().unwrap();
            let subject = ctx.new_string("abbb").unwrap();
            let empty = ctx.new_string("").unwrap();
            let polls = Cell::new(0);
            ctx.runtime.set_interrupt_handler(Some(Box::new(move || {
                polls.set(polls.get() + 1);
                polls.get() == 3
            })));
            assert_eq!(
                replace(ctx, id, subject, empty, Some(&[])),
                Err(Abrupt::Interrupted)
            );
            assert_eq!(last_index(ctx, id), 3);
        });
        runtime.set_interrupt_handler(None);
        runtime.vm.interrupts.begin();
        runtime.with_scope(realm, |ctx| {
            let ctor = ctx.root(Value::object(ctx.realm().regexp_ctor)).unwrap();
            let left = named(ctx, ctor, "leftContext").unwrap();
            let left = string_id(ctx.get(left));
            assert!(ctx.heap().string_units(left).eq("ab".encode_utf16()));
        });
    }
}
