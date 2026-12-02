//! Deterministic counts of construction work, for measuring the fixed-layout
//! construction paths. Only the `ctor-counts` feature compiles them.

use std::cell::Cell;
use std::io::{self, Write};

use crate::value::Value;
use crate::vm::CallFrame;

macro_rules! events {
    ($($name:ident => $label:literal,)+) => {
        // Each variant builds only some of them.
        #[allow(dead_code)]
        #[derive(Clone, Copy, Debug)]
        #[repr(usize)]
        pub(crate) enum Event {
            $($name,)+
        }

        const LABELS: &[&str] = &[$($label,)+];
    };
}

events! {
    Construct => "construct",
    ConstructFrame => "construct-frame",
    ForwardedCall => "forwarded-call",
    ArgumentsObject => "arguments-object",
    AddGenericNew => "add/generic-absent",
    AddGenericShadow => "add/generic-shadow",
    AddCacheFill => "add/cache-fill",
    AddCacheHit => "add/cache-hit",
    AddCacheGrow => "add/cache-grow",
    InitAddGenericNew => "init-add/generic-absent",
    InitAddGenericShadow => "init-add/generic-shadow",
    InitAddCacheFill => "init-add/cache-fill",
    InitAddCacheHit => "init-add/cache-hit",
    InitAddCacheGrow => "init-add/cache-grow",
    SlotBacking => "slot-backing",
    TemplateHit => "template/hit",
    TemplateFields => "template/fields",
    TemplateCold => "template/cold",
    TemplateNested => "template/nested",
    TemplateMiss => "template/miss",
    TemplateFill => "template/fill",
    TemplateFillReject => "template/fill-reject",
    TemplateNoFinalShape => "template/no-final-shape",
}

const COUNT: usize = LABELS.len();

thread_local! {
    static COUNTS: [Cell<u64>; COUNT] = const { [const { Cell::new(0) }; COUNT] };
    static PENDING: Cell<Option<Event>> = const { Cell::new(None) };
}

/// Notes an add made where the frames aren't at hand, for [`take_pending`].
pub(crate) fn pend(event: Event) {
    PENDING.set(Some(event));
}

/// Counts an add noted by [`pend`], as [`add`] does.
pub(crate) fn take_pending(frames: &[CallFrame], stack: &[Value], receiver: Value) {
    let Some(plain) = PENDING.take() else {
        return;
    };
    let init = match plain {
        Event::AddCacheFill => Event::InitAddCacheFill,
        Event::AddCacheHit => Event::InitAddCacheHit,
        Event::AddCacheGrow => Event::InitAddCacheGrow,
        _ => unreachable!(),
    };
    add(frames, stack, receiver, plain, init);
}

#[inline]
pub(crate) fn note(event: Event) {
    note_n(event, 1);
}

#[inline]
pub(crate) fn note_n(event: Event, n: u64) {
    let _ = COUNTS.try_with(|counts| {
        let cell = &counts[event as usize];
        cell.set(cell.get() + n);
    });
}

/// Counts an ordinary property add, also as an initialization add when its
/// receiver is the `this` of the top frame and that frame was entered by
/// construction, or was called directly by one with the same `this` (a
/// forwarded initializer).
pub(crate) fn add(
    frames: &[CallFrame],
    stack: &[Value],
    receiver: Value,
    plain: Event,
    init: Event,
) {
    note(plain);
    if initializing(frames, stack, receiver) {
        note(init);
    }
}

fn initializing(frames: &[CallFrame], stack: &[Value], receiver: Value) -> bool {
    let this_of = |index: usize| stack.get(frames[index].base as usize + 1).copied();
    let Some(top) = frames.len().checked_sub(1) else {
        return false;
    };
    if this_of(top) != Some(receiver) {
        return false;
    }
    frames[top].new_target.is_some()
        || top.checked_sub(1).is_some_and(|below| {
            frames[below].new_target.is_some() && this_of(below) == Some(receiver)
        })
}

/// Writes every nonzero count as `label<TAB>count` and resets them.
pub fn write(mut out: impl Write) -> io::Result<()> {
    let counts: Vec<u64> = COUNTS.with(|counts| counts.iter().map(|c| c.replace(0)).collect());
    for (label, count) in LABELS.iter().zip(counts) {
        writeln!(out, "{label}\t{count}")?;
    }
    Ok(())
}
