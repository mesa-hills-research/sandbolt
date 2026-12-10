use std::fmt::Write;

use crate::atom::Atom;
use crate::heap::Heap;
use crate::ledger::{AllocError, AllocResult, HeapLedger, TrackedBox, TrackedVec};
use crate::object::{ErrorFrame, ErrorKind, FrameSource, ObjectData, ObjectFlags, ObjectKind};
use crate::ops::{call, convert, property};
use crate::root::{ExecCtx, Handle};
use crate::shape::PropFlags;
use crate::string::JsString;
use crate::value::*;
use crate::vm::CallFrame;

const MAX_FRAMES: usize = 64;

// A limit's error reports frames from the record a throw keeps.
const _: () = assert!(crate::LIMIT_FRAMES <= MAX_FRAMES);

/// The most UTF-16 units of a file or function name in a host's frame.
const HOST_NAME_UNITS: usize = 1024;

#[derive(Clone, Copy)]
struct ParseSite<'a> {
    file: &'a str,
    line: u32,
    column: u32,
}

impl<'s> ExecCtx<'_, 's> {
    pub fn capture_stack(&mut self, skip: usize) -> JsResult<Handle<'s>> {
        let frames = active_frames(self, skip)
            .take(MAX_FRAMES)
            .collect::<Vec<_>>();
        let stack = formatted_stack(self, &frames)?;
        self.root(stack)
    }

    #[cfg(feature = "internal")]
    pub fn capture_error_stack(&mut self, error: Handle<'s>) -> JsResult<()> {
        save_error_data(self, self.get(error), 0, None)
    }
}

pub(crate) fn throw_syntax_error(
    ctx: &mut ExecCtx<'_, '_>,
    message: &str,
    file: &str,
    line: u32,
    column: u32,
) -> Abrupt {
    let thrown = ctx.throw_error(ErrorKind::Syntax, message);
    // A stop that came while the error was made leaves no error to mark.
    if thrown == Abrupt::Thrown && !ctx.is_oom() {
        let error = ctx.pending_exception().unwrap();
        if let Err(interrupted) =
            save_error_data(ctx, error, 0, Some(ParseSite { file, line, column }))
        {
            return interrupted;
        }
    }
    thrown
}

pub(crate) fn capture_constructor(ctx: &mut ExecCtx<'_, '_>, error: Value) -> JsResult<()> {
    save_error_data(ctx, error, 1, None)
}

pub(crate) fn capture_on_object<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    target: Handle<'s>,
    filter: Value,
) -> JsResult<()> {
    ctx.object_id(target)?;
    let skip = ctx
        .runtime
        .vm
        .frames
        .iter()
        .rev()
        .position(|frame| Value::object(frame.callee) == filter)
        .map_or(1, |index| index + 1);
    if let Some(stack) = build_stack(ctx, ctx.get(target), skip, None, None)? {
        let stack = ctx.root(stack)?;
        // DefinePropertyOrThrow: a non-extensible object without the property, or a
        // non-configurable `stack`, rejects it.
        let desc = property::PropertyDescriptor {
            value: Some(stack),
            writable: Some(true),
            enumerable: Some(false),
            configurable: Some(true),
            ..Default::default()
        };
        if !property::define_own_property(ctx, target, Atom::get("stack"), desc)? {
            return Err(ctx.throw_type_error("cannot define property stack"));
        }
    }
    Ok(())
}

fn save_error_data(
    ctx: &mut ExecCtx<'_, '_>,
    error: Value,
    skip: usize,
    parse: Option<ParseSite<'_>>,
) -> JsResult<()> {
    let Some(id) = error.as_object() else {
        return Ok(());
    };
    let object = ctx.heap().object(id);
    if !matches!(&object.data, ObjectData::Error(data) if data.stack == Value::UNDEFINED)
        || has_own_stack(ctx.heap(), id)
    {
        return Ok(());
    }
    if let Some(stack) = build_stack(ctx, error, skip, parse, Some(id))?
        && !has_own_stack(ctx.heap(), id)
    {
        let object = ctx.runtime.heap.objects.write(id).unwrap();
        let ObjectData::Error(data) = &mut object.data else {
            unreachable!()
        };
        data.stack = stack;
    }
    Ok(())
}

fn has_own_stack(heap: &Heap, id: ObjId) -> bool {
    heap.shape(heap.object(id).shape)
        .find(Atom::get("stack"))
        .is_some()
}

fn build_stack(
    ctx: &mut ExecCtx<'_, '_>,
    target: Value,
    skip: usize,
    parse: Option<ParseSite<'_>>,
    save_frames: Option<ObjId>,
) -> JsResult<Option<Value>> {
    if ctx.runtime.vm.stack_capture.is_some() {
        return Ok(None);
    }
    // The callback may throw or collect while the original exception is suspended.
    let pending = ctx.take_exception();
    ctx.runtime.vm.stack_capture = Some((target, pending.map(|(value, _)| value)));
    let thrown = ctx.runtime.vm.thrown_frames.set_aside();
    let result = build_stack_inner(ctx, target, skip, parse, save_frames);
    let oom = result == Err(Abrupt::Thrown) && ctx.is_oom();
    ctx.take_exception();
    if result != Err(Abrupt::Interrupted)
        && !oom
        && let Some((value, pending_oom)) = pending
    {
        ctx.throw_value(value, pending_oom);
    }
    ctx.runtime.vm.stack_capture = None;
    ctx.runtime.vm.thrown_frames.restore(thrown);
    match result {
        Ok(stack) => Ok(Some(stack)),
        Err(Abrupt::Thrown) if oom => Err(ctx.rethrow_oom()),
        Err(Abrupt::Thrown) => Ok(Some(Value::NULL)),
        Err(Abrupt::Interrupted) => Err(Abrupt::Interrupted),
    }
}

fn build_stack_inner(
    ctx: &mut ExecCtx<'_, '_>,
    target: Value,
    skip: usize,
    parse: Option<ParseSite<'_>>,
    save_frames: Option<ObjId>,
) -> JsResult<Value> {
    let value = ctx.realm().error_stack_limit;
    let overflow = ctx.heap().emergency_kind(target) == Some(ErrorKind::Range);
    let limit = if let Some(n) = value.as_number() {
        n
    } else if overflow {
        0.0
    } else {
        match ctx.with_scope(|ctx| {
            let value = ctx.root(value)?;
            convert::to_number(ctx, value)
        }) {
            Ok(n) => n,
            Err(Abrupt::Thrown) => {
                if ctx.is_oom() {
                    return Err(Abrupt::Thrown);
                }
                ctx.take_exception();
                0.0
            }
            Err(Abrupt::Interrupted) => return Err(Abrupt::Interrupted),
        }
    } as usize;
    let limit = limit.min(MAX_FRAMES);
    // An overflow saves as many frames as the engine reports for the limit,
    // whatever the script set, and its `stack` still shows `limit`.
    let keep = if overflow {
        limit.max(crate::LIMIT_FRAMES)
    } else {
        limit
    };
    let mut frames = active_frames(ctx, skip)
        .take(keep.saturating_sub(usize::from(parse.is_some())))
        .collect::<Vec<_>>();
    if let Some(id) = save_frames {
        let first = ctx.allocate(|runtime| {
            let heap = &mut runtime.heap;
            let mut saved = TrackedVec::new();
            let parse = parse.filter(|_| limit > 0);
            saved.try_reserve_exact(&heap.ledger, frames.len() + usize::from(parse.is_some()))?;
            let first = if let Some(site) = parse {
                let file = JsString::from_str(&heap.ledger, site.file)?;
                let file = heap.strings.insert(&heap.ledger, file)?;
                let frame = ErrorFrame {
                    source: FrameSource::Parse {
                        file,
                        line: site.line,
                        column: site.column,
                    },
                    function: None,
                    name: None,
                    constructor: false,
                };
                saved.push_reserved(frame);
                Some(frame)
            } else {
                None
            };
            // Only CallSites expose functions. A plain stack should not retain closures.
            for &frame in &frames {
                saved.push_reserved(ErrorFrame {
                    function: None,
                    ..frame
                });
            }
            let ObjectData::Error(data) = &mut heap.objects.write(id).unwrap().data else {
                unreachable!()
            };
            data.frames = saved;
            Ok(first)
        })?;
        frames.truncate(limit.saturating_sub(usize::from(parse.is_some())));
        if let Some(first) = first {
            frames.insert(0, first);
        }
    }
    frames.truncate(limit);
    let prepare = ctx.realm().error_prepare_stack;
    if !overflow
        && prepare
            .as_object()
            .is_some_and(|id| call::is_callable(ctx.heap(), id))
    {
        return ctx.with_scope(|ctx| {
            let prepare = ctx.root(prepare)?;
            let target = ctx.root(target)?;
            let this = ctx.root(Value::object(ctx.realm().error_ctor))?;
            let sites = ctx.new_array()?;
            let proto = ctx.realm().callsite_proto;
            let array = ctx.get(sites);
            for (i, &frame) in frames.iter().enumerate() {
                ctx.with_scope(|ctx| {
                    let sites = ctx.root(array)?;
                    let site = ctx.make_object(Some(proto), ObjectFlags::EXTENSIBLE, |ledger| {
                        Ok(ObjectKind::CallSite(TrackedBox::new(ledger, frame)?))
                    })?;
                    crate::builtins::define_data(
                        ctx,
                        sites,
                        crate::atom::PropKey::index(i as u32).unwrap(),
                        site,
                        PropFlags::DEFAULT_DATA,
                    )
                })?;
            }
            let args = ctx.args(&[target, sites])?;
            call::call(ctx, prepare, this, args)
        });
    }
    formatted_stack(ctx, &frames)
}

fn active_frames<'a>(
    ctx: &'a ExecCtx<'_, '_>,
    skip: usize,
) -> impl Iterator<Item = ErrorFrame> + 'a {
    let heap = ctx.heap();
    let mut barrier = false;
    ctx.runtime
        .vm
        .frames
        .iter()
        .rev()
        .skip(skip)
        .map_while(move |frame| {
            if barrier {
                return None;
            }
            barrier = frame
                .code
                .and_then(|code| heap.bytecode.get(code)?.compiled.as_ref())
                .is_some_and(|f| f.flags.backtrace_barrier);
            Some(active_frame(heap, frame))
        })
}

fn active_frame(heap: &Heap, frame: &CallFrame) -> ErrorFrame {
    let function = heap.object(frame.callee);
    let name = heap
        .shape(function.shape)
        .find(Atom::get("name"))
        .and_then(|(index, _)| match function.props()[index].decode() {
            ValueKind::String(id) if heap.string_units(id).next().is_some_and(|u| u != 0) => {
                Some(id)
            }
            _ => None,
        });
    ErrorFrame {
        source: frame
            .code
            .map_or(FrameSource::Native, |code| FrameSource::Bytecode {
                code,
                pc: frame.last_pc,
            }),
        function: Some(frame.callee),
        name,
        constructor: frame.new_target.is_some(),
    }
}

struct StackText<'a> {
    ledger: &'a HeapLedger,
    units: TrackedVec<u16>,
    error: Option<AllocError>,
}

impl StackText<'_> {
    fn add(&mut self, units: impl Iterator<Item = u16>) -> AllocResult<()> {
        for unit in units {
            self.units.push(self.ledger, unit)?;
        }
        Ok(())
    }

    fn push_str(&mut self, text: &str) -> AllocResult<()> {
        self.add(text.encode_utf16())
    }
}

impl Write for StackText<'_> {
    fn write_str(&mut self, text: &str) -> std::fmt::Result {
        self.push_str(text).map_err(|error| {
            self.error = Some(error);
            std::fmt::Error
        })
    }
}

fn formatted_stack(ctx: &mut ExecCtx<'_, '_>, frames: &[ErrorFrame]) -> JsResult<Value> {
    ctx.allocate(|runtime| {
        let heap = &mut runtime.heap;
        let mut text = StackText {
            ledger: &heap.ledger,
            units: TrackedVec::new(),
            error: None,
        };
        for frame in frames {
            text.push_str("    at ")?;
            if !matches!(frame.source, FrameSource::Parse { .. }) {
                if let Some(name) = frame.name {
                    text.add(name_units(heap, name))?;
                } else {
                    text.push_str("<anonymous>")?;
                }
                text.push_str(" (")?;
            }
            if let Some((file, line, column)) = frame_location(heap, frame.source) {
                match file {
                    FrameFile::Utf8(file) => text.push_str(file)?,
                    FrameFile::Js(file) => text.add(heap.string_units(file))?,
                }
                write!(&mut text, ":{line}:{column}")
                    .map_err(|_| text.error.unwrap_or(AllocError::Limit))?;
            } else {
                text.push_str(if matches!(frame.source, FrameSource::Native) {
                    "native"
                } else {
                    "missing"
                })?;
            }
            text.push_str(if matches!(frame.source, FrameSource::Parse { .. }) {
                "\n"
            } else {
                ")\n"
            })?;
        }
        let string = JsString::from_utf16(&heap.ledger, &text.units)?;
        Ok(Value::string(heap.strings.insert(&heap.ledger, string)?))
    })
}

fn name_units(heap: &Heap, name: StrId) -> impl Iterator<Item = u16> + '_ {
    heap.string_units(name).take_while(|&unit| unit != 0)
}

pub(crate) fn callsite_name(ctx: &mut ExecCtx<'_, '_>, name: Option<StrId>) -> JsResult<Value> {
    let Some(name) = name else {
        return Ok(Value::NULL);
    };
    let len = name_units(ctx.heap(), name).count();
    if len == ctx.heap().string(name).len() as usize {
        return Ok(Value::string(name));
    }
    ctx.allocate(|runtime| {
        let heap = &mut runtime.heap;
        let string = JsString::from_units(
            &heap.ledger,
            len,
            name_units(heap, name).any(|u| u > 255),
            name_units(heap, name),
        )?;
        Ok(Value::string(heap.strings.insert(&heap.ledger, string)?))
    })
}

enum FrameFile<'a> {
    Utf8(&'a str),
    Js(StrId),
}

fn frame_location(heap: &Heap, source: FrameSource) -> Option<(FrameFile<'_>, u32, u32)> {
    match source {
        FrameSource::Parse { file, line, column } => Some((FrameFile::Js(file), line, column)),
        FrameSource::Native => None,
        FrameSource::Bytecode { code, pc } => {
            let f = heap.bytecode.get(code)?.compiled.as_ref()?;
            let end = f.pc_map.partition_point(|p| p.pc <= pc);
            let byte = f.pc_map[..end]
                .last()
                .map_or(f.source_start, |p| p.byte_offset);
            let lines = &f.metadata.line_starts;
            let line = lines
                .partition_point(|&start| start <= byte)
                .saturating_sub(1);
            let column = byte.saturating_sub(lines[line]) + 1;
            let file = std::str::from_utf8(&f.filename).expect("UTF-8 filename");
            Some((FrameFile::Utf8(file), line as u32 + 1, column))
        }
    }
}

pub(crate) fn callsite_position(heap: &Heap, source: FrameSource) -> Option<(u32, u32)> {
    frame_location(heap, source).map(|(_, line, column)| (line, column))
}

pub(crate) fn callsite_file(ctx: &mut ExecCtx<'_, '_>, source: FrameSource) -> JsResult<Value> {
    match source {
        FrameSource::Native => Ok(Value::NULL),
        FrameSource::Parse { file, .. } => Ok(Value::string(file)),
        FrameSource::Bytecode { .. } => ctx.allocate(|runtime| {
            let heap = &mut runtime.heap;
            let Some((FrameFile::Utf8(file), _, _)) = frame_location(heap, source) else {
                return Ok(Value::NULL);
            };
            let string = JsString::from_str(&heap.ledger, file)?;
            Ok(Value::string(heap.strings.insert(&heap.ledger, string)?))
        }),
    }
}

fn host_frame(heap: &Heap, frame: &ErrorFrame) -> Option<crate::Frame> {
    let (file, line, column) = frame_location(heap, frame.source)?;
    let file = match file {
        FrameFile::Utf8(file) => host_text(file.encode_utf16()),
        FrameFile::Js(file) => host_text(heap.string_units(file)),
    };
    let function = frame
        .name
        .map_or_else(String::new, |id| host_text(name_units(heap, id)));
    Some(crate::Frame {
        file,
        function,
        line,
        column,
    })
}

/// A file or function name for a host's frame, cut as [`host_text`] cuts.
pub(crate) fn host_name(name: &str) -> String {
    host_text(name.encode_utf16())
}

/// Text for a host's frame, cut to [`HOST_NAME_UNITS`] without splitting a
/// surrogate pair. A lone surrogate becomes U+FFFD.
fn host_text(units: impl Iterator<Item = u16>) -> String {
    let mut text = String::new();
    let mut room = HOST_NAME_UNITS;
    for c in char::decode_utf16(units) {
        let c = c.unwrap_or(char::REPLACEMENT_CHARACTER);
        let Some(left) = room.checked_sub(c.len_utf16()) else {
            break;
        };
        room = left;
        text.push(c);
    }
    text
}

/// The frames an error saved when its stack was captured, as many as
/// `Error.stackTraceLimit` allowed, or `None` for a value that captured none.
pub(crate) fn saved_frames(ctx: &ExecCtx<'_, '_>, error: Value) -> Option<Vec<crate::Frame>> {
    let id = error.as_object()?;
    let ObjectData::Error(data) = &ctx.heap().object(id).data else {
        return None;
    };
    if data.stack == Value::UNDEFINED {
        return None;
    }
    Some(
        data.frames
            .iter()
            .filter_map(|frame| host_frame(ctx.heap(), frame))
            .collect(),
    )
}

pub(crate) fn native_stack(ctx: &mut ExecCtx<'_, '_>, value: Value) -> JsResult<Value> {
    if let Some(id) = value.as_object()
        && matches!(&ctx.heap().object(id).data, ObjectData::DomException(_))
    {
        ctx.with_scope(|ctx| {
            let error = ctx.root(value)?;
            save_dom_stack(ctx, error, 1)
        })?;
    }
    Ok(value)
}

fn save_dom_stack<'s>(ctx: &mut ExecCtx<'_, 's>, error: Handle<'s>, skip: usize) -> JsResult<()> {
    let current = property::get_own_property_descriptor(ctx, error, Atom::get("stack"))?;
    if current.is_some_and(|d| matches!(d.value.map(Value::decode), Some(ValueKind::String(s)) if ctx.heap().string(s).is_empty())) {
        let stack = ctx.capture_stack(skip)?;
        property::define_own_property(ctx, error, Atom::get("stack"), property::PropertyDescriptor { value: Some(stack), ..Default::default() })?;
    }
    Ok(())
}

/// Records where the pending exception was thrown, the innermost frames as
/// many as an error's stack keeps, without the functions themselves.
pub(crate) fn capture_frames(ctx: &mut ExecCtx<'_, '_>) {
    let mut frames = std::mem::take(&mut ctx.runtime.vm.thrown_frames);
    frames.record(
        active_frames(ctx, 0)
            .take(MAX_FRAMES)
            .map(|frame| ErrorFrame {
                function: None,
                ..frame
            }),
    );
    ctx.runtime.vm.thrown_frames = frames;
}

/// The host's frames for where the pending exception was thrown, leaving
/// none recorded.
pub(crate) fn take_thrown_frames(runtime: &mut crate::realm::Runtime) -> Vec<crate::Frame> {
    let frames = runtime
        .vm
        .thrown_frames
        .current()
        .iter()
        .filter_map(|frame| host_frame(&runtime.heap, frame))
        .collect();
    runtime.vm.thrown_frames.clear();
    frames
}

/// Keeps where the script was when a stop first reached the frames that
/// run it, at most [`crate::LIMIT_FRAMES`] of them, for the host's error.
pub(crate) fn capture_stop(ctx: &mut ExecCtx<'_, '_>) {
    if !ctx.runtime.vm.interrupts.raised() || !ctx.runtime.vm.stop_frames.is_empty() {
        return;
    }
    let frames = active_frames(ctx, 0)
        .filter_map(|frame| host_frame(ctx.heap(), &frame))
        .take(crate::LIMIT_FRAMES)
        .collect();
    ctx.runtime.vm.stop_frames = frames;
}

pub(crate) fn capture_throw(ctx: &mut ExecCtx<'_, '_>) -> JsResult<()> {
    if ctx.runtime.vm.stack_capture.is_some() {
        return Ok(());
    }
    if ctx.runtime.vm.thrown_frames.is_empty() {
        capture_frames(ctx);
    }
    let Some(value) = ctx.pending_exception().filter(|_| !ctx.is_oom()) else {
        return Ok(());
    };
    let Some(id) = value.as_object() else {
        return Ok(());
    };
    match &ctx.heap().object(id).data {
        ObjectData::Error(_) => save_error_data(ctx, value, 0, None)?,
        ObjectData::DomException(_) => {
            let result = ctx.with_scope(|ctx| {
                let root = ctx.root(value)?;
                save_dom_stack(ctx, root, 0)
            });
            match result {
                Ok(()) => ctx.throw_value(value, false),
                Err(Abrupt::Interrupted) => return Err(Abrupt::Interrupted),
                Err(Abrupt::Thrown) if ctx.is_oom() => return Err(Abrupt::Thrown),
                Err(Abrupt::Thrown) => ctx.throw_value(value, false),
            };
        }
        _ => {}
    }
    Ok(())
}
