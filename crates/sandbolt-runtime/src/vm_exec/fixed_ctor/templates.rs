//! Each `new` site can use a template that describes the finished object
//! and when it's safe to build it without entering the constructor's frame.
//! For a `Class.create` wrapper this skips both the wrapper's frame and the
//! frame of the initializer it calls.
//!
//! When filling the template, the engine checks the live heap to prove that
//! no read can call user code and each store adds an own data property. It
//! records each object it checks as a witness. The witness's immutable
//! shape fixes its descriptors and prototype. The engine also records the
//! slot and value of each data property read (`initialize`, `apply`, or a
//! property on the path to a nested callee).
//!
//! On a hit, the engine compares the witnesses' shapes, the recorded
//! values, and the constructor's own `prototype` slot. It repeats the stack
//! checks the skipped frames would have made. This avoids walking the
//! prototype chain or searching for descriptors.

use std::cell::Cell;

use sandbolt_bytecode::{BuiltinAtom, FunctionKind};

use super::{Body, MAX_CALLEE_READS, MAX_FIELDS, MAX_NESTED_ARGS, Source, recognize};
use crate::arena::Arena;
use crate::atom::{Atom, KeyKind, PropKey};
use crate::heap::{BigIntData, Heap, HeapBudget};
use crate::ledger::{AllocResult, TrackedBox};
use crate::object::{JsObject, ObjectData, ObjectFlags};
use crate::shape::{PropFlags, Shape, ShapeProp};
use crate::string::JsString;
use crate::value::{BcId, ModId, ObjId, ShapeId, Value, ValueKind};
use crate::vm::{BytecodeFunc, CompiledFunc, Interrupts};

/// The most objects one construction's proofs read.
const MAX_WITNESSES: usize = 8;
/// How far up a chain a field's permission may look.
const MAX_HOPS: usize = 3;
/// Lasting fill failures a site tries before it stops filling.
const MAX_FAILURES: u8 = 8;
/// The most arguments a forwarded construction takes, as the forwarding does.
const MAX_FORWARDED_ARGS: usize = 8;
/// `Site::state` when the site holds a template.
const FILLED: u8 = u8::MAX;

/// One constructor's part of a template.
#[derive(Debug)]
struct Core {
    ctor: ObjId,
    ctor_shape: ShapeId,
    proto_slot: u32,
    proto: ObjId,
    finish: ShapeId,
    body: BcId,
    witnesses: [(ObjId, ShapeId); MAX_WITNESSES],
    witness_count: u8,
    /// The holder, slot, and value for each read in a forwarded
    /// construction.
    reads: [(ObjId, u32, Value); 2],
    read_count: u8,
    /// Values the constructor's frame (the wrapper's, if forwarded) checks
    /// for past the call's operands.
    outer: u32,
    /// For a forwarded construction, the wrapper frame's floor past the
    /// call's base, and the values the initializer's frame checks for.
    forwarded: Option<(u32, u32)>,
    /// The floor of the frame that runs the body, past that frame's base.
    body_floor: u32,
    len: u8,
    sources: [Source; MAX_FIELDS],
}

impl Core {
    fn ticks(&self) -> u32 {
        1 + u32::from(self.forwarded.is_some())
    }
}

/// A nested `new A.B.C(args)` in the constructor body. Stores the callee's
/// template and the reads used to find it. Each read records the holder's
/// shape, the slot, and the value.
#[derive(Debug)]
struct Nested {
    lexical_epoch: usize,
    path: [(ObjId, ShapeId, u32, Value); 1 + MAX_CALLEE_READS],
    path_len: u8,
    args: [Source; MAX_NESTED_ARGS],
    argc: u8,
    core: Core,
}

/// What a `new` site learned about its constructor.
#[derive(Debug)]
pub(crate) struct Template {
    core: Core,
    nested: Option<Nested>,
}

/// A `new` site's template cache. `state` is FILLED or the lasting failures
/// so far. A site that has failed `MAX_FAILURES` times is dead, so a miss
/// there costs one byte's test.
pub(crate) struct Site {
    state: Cell<u8>,
    template: Cell<Option<TrackedBox<Template>>>,
}

impl std::fmt::Debug for Site {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Site")
            .field("state", &self.state.get())
            .finish()
    }
}

impl Site {
    pub(crate) const fn new() -> Self {
        Self {
            state: Cell::new(0),
            template: Cell::new(None),
        }
    }

    /// Whether the site may hit or fill.
    #[inline]
    pub(crate) fn live(&self) -> bool {
        let state = self.state.get();
        state == FILLED || state < MAX_FAILURES
    }

    /// Drops the template, whose ids may name slots a collection is about to
    /// recycle. A site that gave up stays given up.
    pub(crate) fn forget(&self) {
        if self.template.take().is_some() {
            self.state.set(0);
        }
    }

    #[cfg(test)]
    pub(crate) fn filled(&self) -> bool {
        self.state.get() == FILLED
    }

    /// Runs `f` on the template without copying it out of its cell. Nothing
    /// `f` calls can reach this site again.
    fn with<R>(&self, f: impl FnOnce(&Template) -> R) -> Option<R> {
        let template = self.template.take();
        let result = template.as_deref().map(f);
        self.template.set(template);
        result
    }
}

/// The call's view of the VM, for the stack checks the skipped frames would
/// have made (`VmState::check_budget_at`).
pub(crate) struct Budget {
    pub frames: usize,
    pub frame_capacity: usize,
    pub stack_capacity: usize,
    pub reentry_depth: usize,
    pub stack_bytes: usize,
}

impl Budget {
    pub(crate) fn of(vm: &crate::vm::VmState) -> Self {
        Self {
            frames: vm.frames.len(),
            frame_capacity: vm.frames.capacity(),
            stack_capacity: vm.stack.capacity(),
            reentry_depth: vm.reentry_depth,
            stack_bytes: vm.limits.stack_bytes,
        }
    }

    fn fits(&self, stack_len: usize, values: usize, frames: usize) -> bool {
        let usage = stack_len
            .saturating_add(values)
            .saturating_mul(size_of::<Value>())
            .saturating_add(
                self.frames
                    .saturating_add(frames)
                    .saturating_mul(size_of::<crate::vm::CallFrame>()),
            )
            .saturating_add(self.reentry_depth.saturating_mul(crate::vm::REENTRY_COST));
        usage <= self.stack_bytes && self.reentry_depth <= crate::vm::MAX_REENTRY_DEPTH
    }

    /// Checks whether construction with the callee at `base` and `extra`
    /// additional frames would pass the original stack checks without
    /// growing the stack or frame storage. For a forwarded call the
    /// original checks are those of forwarding rather than generic `apply`.
    fn room(&self, core: &Core, base: usize, argc: usize, extra: usize) -> bool {
        let top = base + 2 + argc;
        let outer = core.outer as usize;
        // The constructor's frame, and the roots that pick its prototype.
        if !self.fits(top, outer, extra + 1)
            || self.stack_capacity.saturating_sub(top) < outer.max(4) + 1
            || self.frames + extra + 1 > self.frame_capacity
        {
            return false;
        }
        let Some((floor, inner)) = core.forwarded else {
            return true;
        };
        // The wrapper's forward to the initializer (`enter_forwarded_arguments`).
        let floor = base + floor as usize;
        let original_peak = floor + 8 + argc;
        let callee_top = floor + 2 + argc;
        let peak = original_peak.max(callee_top + inner as usize);
        self.reentry_depth == 0
            && argc <= MAX_FORWARDED_ARGS
            && self.frames + extra + 2 <= self.frame_capacity
            && peak < u32::MAX as usize
            && self.stack_capacity > peak
            && self.fits(original_peak, 0, extra + 2)
            && self.fits(callee_top, inner as usize, extra + 2)
    }
}

/// The heap parts a hit reads and builds into.
pub(crate) struct Parts<'h> {
    pub objects: &'h mut Arena<JsObject>,
    pub shapes: &'h Arena<Shape>,
    pub bytecode: &'h Arena<BytecodeFunc>,
    pub strings: &'h Arena<JsString>,
    pub bigints: &'h Arena<BigIntData>,
    pub ledger: &'h HeapBudget,
    pub building_shapes: bool,
    pub lexical_epoch: usize,
}

/// What a site's template did for a construction.
pub(crate) enum Outcome {
    Built(ObjId),
    /// The constructor or heap no longer satisfies the proof. Refill the
    /// template.
    Stale,
    /// The proof holds, but this construction can't skip its frames now.
    Decline,
    /// The proof holds, but building needs a collection first.
    Cold,
}

/// The objects to build on a hit. Build any nested object first.
struct Plan {
    finish: ShapeId,
    values: [Value; MAX_FIELDS],
    len: usize,
    /// The nested object's field, shape, and values.
    nested: Option<(usize, ShapeId, [Value; MAX_FIELDS], usize)>,
    ticks: u32,
}

/// The engine's ToBoolean (`ops::convert::to_boolean_value`), from the arenas
/// it reads.
fn truthy(
    objects: &Arena<JsObject>,
    strings: &Arena<JsString>,
    bigints: &Arena<BigIntData>,
    value: Value,
) -> bool {
    match value.decode() {
        ValueKind::Null | ValueKind::Undefined | ValueKind::Uninitialized | ValueKind::Empty => {
            false
        }
        ValueKind::Bool(v) => v,
        ValueKind::Int32(v) => v != 0,
        ValueKind::Float64(v) => v != 0.0 && !v.is_nan(),
        ValueKind::ShortBigInt(v) => v != 0,
        ValueKind::String(id) => !strings.get(id).unwrap().is_empty(),
        ValueKind::BigInt(id) => bigints.get(id).unwrap().limbs.iter().any(|&n| n != 0),
        ValueKind::Object(id) => !objects
            .get(id)
            .unwrap()
            .flags
            .contains(ObjectFlags::IS_HTML_DDA),
        _ => true,
    }
}

fn values(parts: &Parts<'_>, sources: &[Source], args: &[Value]) -> [Value; MAX_FIELDS] {
    let arg = |n: u16| {
        args.get(usize::from(n))
            .copied()
            .unwrap_or(Value::UNDEFINED)
    };
    let mut values = [Value::UNDEFINED; MAX_FIELDS];
    for (slot, &source) in values.iter_mut().zip(sources) {
        *slot = match source {
            Source::Arg(n) => arg(n),
            Source::TruthyOr(n, default) => {
                let value = arg(n);
                if truthy(parts.objects, parts.strings, parts.bigints, value) {
                    value
                } else {
                    Value::int32(default)
                }
            }
            Source::Int(n) => Value::int32(n),
            Source::Nested => Value::UNDEFINED,
        };
    }
    values
}

/// Whether a core's proof still holds for a construction of `callee`.
fn holds(parts: &Parts<'_>, core: &Core, callee: Value) -> bool {
    let objects = &*parts.objects;
    callee == Value::object(core.ctor)
        && objects.get_weak(core.ctor).is_some_and(|ctor| {
            ctor.shape == core.ctor_shape
                && ctor.props()[core.proto_slot as usize] == Value::object(core.proto)
        })
        && core.witnesses[..usize::from(core.witness_count)]
            .iter()
            .all(|&(id, shape)| objects.get_weak(id).is_some_and(|o| o.shape == shape))
        && core.reads[..usize::from(core.read_count)]
            .iter()
            .all(|&(id, slot, value)| {
                objects
                    .get_weak(id)
                    .is_some_and(|o| o.props()[slot as usize] == value)
            })
        && parts.shapes.get_weak(core.finish).is_some()
        && parts.bytecode.get_weak(core.body).is_some()
}

fn plan(
    parts: &Parts<'_>,
    template: &Template,
    stack: &[Value],
    base: usize,
    argc: usize,
    budget: &Budget,
    interrupts: &Interrupts,
) -> Result<Plan, Outcome> {
    let core = &template.core;
    // `super(...)` constructs with another new.target, which a template
    // doesn't build.
    if stack[base + 1] != stack[base] {
        return Err(Outcome::Decline);
    }
    if !holds(parts, core, stack[base]) {
        return Err(Outcome::Stale);
    }
    let args = &stack[base + 2..base + 2 + argc];
    let mut ticks = core.ticks();
    let mut forwarded = core.forwarded.is_some();
    let mut nested = None;
    if let Some(inner) = &template.nested {
        let objects = &*parts.objects;
        let path = &inner.path[..usize::from(inner.path_len)];
        let read = path.iter().all(|&(id, shape, slot, value)| {
            objects
                .get_weak(id)
                .is_some_and(|o| o.shape == shape && o.props()[slot as usize] == value)
        });
        let callee = Value::object(inner.core.ctor);
        if inner.lexical_epoch != parts.lexical_epoch || !read || !holds(parts, &inner.core, callee)
        {
            return Err(Outcome::Stale);
        }
        // The nested callee sits on the body frame's operands, above `this`.
        let body_base = base + core.forwarded.map_or(0, |(floor, _)| floor as usize);
        let inner_base = body_base + core.body_floor as usize + 1;
        let frames = 1 + usize::from(core.forwarded.is_some());
        let argc = usize::from(inner.argc);
        if !budget.room(&inner.core, inner_base, argc, frames) {
            return Err(Outcome::Decline);
        }
        let inner_args = values(parts, &inner.args[..argc], args);
        let inner_values = values(
            parts,
            &inner.core.sources[..usize::from(inner.core.len)],
            &inner_args[..argc],
        );
        let field = core.sources[..usize::from(core.len)]
            .iter()
            .position(|&source| source == Source::Nested)
            .ok_or(Outcome::Stale)?;
        nested = Some((
            field,
            inner.core.finish,
            inner_values,
            usize::from(inner.core.len),
        ));
        ticks += inner.core.ticks();
        forwarded |= inner.core.forwarded.is_some();
    }
    // With interrupts active, forwarded construction uses generic `apply`
    // because it polls. Otherwise the accumulated ticks must stay below the
    // polling threshold.
    let ticks_ok = !interrupts.active() || (!forwarded && interrupts.can_tick(ticks));
    if parts.building_shapes
        || parts.ledger.failpoint_armed()
        || !ticks_ok
        || !budget.room(core, base, argc, 0)
    {
        return Err(Outcome::Decline);
    }
    Ok(Plan {
        finish: core.finish,
        values: values(parts, &core.sources[..usize::from(core.len)], args),
        len: usize::from(core.len),
        nested,
        ticks,
    })
}

/// Inserts one finished ordinary object.
fn insert(
    objects: &mut Arena<JsObject>,
    ledger: &HeapBudget,
    finish: ShapeId,
    values: &[Value],
) -> AllocResult<ObjId> {
    let object = JsObject::ordinary_with(ledger, finish, ObjectFlags::EXTENSIBLE, values)?;
    objects.insert(ledger, object)
}

fn build(parts: &mut Parts<'_>, plan: &mut Plan) -> AllocResult<ObjId> {
    if let Some((field, finish, values, len)) = plan.nested {
        let inner = insert(parts.objects, parts.ledger, finish, &values[..len])?;
        plan.values[field] = Value::object(inner);
    }
    insert(
        parts.objects,
        parts.ledger,
        plan.finish,
        &plan.values[..plan.len],
    )
}

/// Builds the construction at `base` from the site's template, without a
/// collection.
#[inline(never)]
pub(crate) fn construct(
    mut parts: Parts<'_>,
    site: &Site,
    stack: &[Value],
    base: usize,
    argc: usize,
    budget: &Budget,
    interrupts: &mut Interrupts,
) -> Outcome {
    if site.state.get() != FILLED {
        return Outcome::Stale;
    }
    let planned = site
        .with(|t| plan(&parts, t, stack, base, argc, budget, interrupts))
        .unwrap_or(Err(Outcome::Stale));
    let mut plan = match planned {
        Ok(plan) => plan,
        Err(outcome) => return outcome,
    };
    if parts.ledger.should_collect() {
        return Outcome::Cold;
    }
    match build(&mut parts, &mut plan) {
        Ok(id) => {
            interrupts.consume(plan.ticks);
            note_nested(&plan);
            Outcome::Built(id)
        }
        Err(_) => Outcome::Cold,
    }
}

/// Runs `construct` when allocation may require collection first. Returns
/// an allocation error so the caller can collect and retry, or `None` if
/// the template no longer applies.
pub(crate) fn construct_cold(
    mut parts: Parts<'_>,
    site: &Site,
    stack: &[Value],
    base: usize,
    argc: usize,
    budget: &Budget,
    interrupts: &mut Interrupts,
) -> AllocResult<Option<ObjId>> {
    if site.state.get() != FILLED {
        return Ok(None);
    }
    let planned = site.with(|t| plan(&parts, t, stack, base, argc, budget, interrupts));
    let Some(Ok(mut plan)) = planned else {
        return Ok(None);
    };
    let id = build(&mut parts, &mut plan)?;
    interrupts.consume(plan.ticks);
    note_nested(&plan);
    Ok(Some(id))
}

fn note_nested(plan: &Plan) {
    if plan.nested.is_some() {
        #[cfg(test)]
        super::bump(&super::NESTED_HITS);
        #[cfg(feature = "ctor-counts")]
        crate::ctor_count::note(crate::ctor_count::Event::TemplateNested);
    }
    #[cfg(feature = "ctor-counts")]
    crate::ctor_count::note_n(crate::ctor_count::Event::TemplateFields, plan.len as u64);
}

/// Proves a template for constructing `callee` with `argc` arguments and
/// stores it, or counts the failure if its reason lasts. A missing empty or
/// final shape doesn't last, since the next ordinary construction makes it.
#[cold]
#[inline(never)]
pub(crate) fn refill(
    heap: &Heap,
    modules: &[ModId],
    site: &Site,
    callee: Value,
    argc: usize,
    lexical_epoch: usize,
) {
    #[cfg(test)]
    if super::SKIP_TEMPLATES.get() {
        return;
    }
    // An armed failpoint counts allocations, so an optional one mustn't run.
    if heap.ledger.failpoint_armed() {
        return;
    }
    #[cfg(test)]
    super::bump(&super::FILLS);
    // A failed fill keeps the old template even though it no longer hits.
    // Its final shapes can replace transitions pruned by the collector
    // because objects built from templates never recreate them.
    let hints = site
        .with(|t| {
            [
                Some(t.core.finish),
                t.nested.as_ref().map(|n| n.core.finish),
            ]
        })
        .unwrap_or([None; 2]);
    let proof = prove(heap, modules, callee, argc, lexical_epoch, hints)
        .and_then(|template| TrackedBox::new(&heap.ledger, template).map_err(|_| false));
    #[cfg(feature = "ctor-counts")]
    crate::ctor_count::note(if proof.is_ok() {
        crate::ctor_count::Event::TemplateFill
    } else {
        crate::ctor_count::Event::TemplateFillReject
    });
    match proof {
        Ok(template) => {
            site.template.set(Some(template));
            site.state.set(FILLED);
        }
        Err(lasting) => {
            let failures = match site.state.get() {
                FILLED => 0,
                n => n,
            };
            site.state.set(failures + u8::from(lasting));
        }
    }
}

fn prove(
    heap: &Heap,
    modules: &[ModId],
    callee: Value,
    argc: usize,
    lexical_epoch: usize,
    hints: [Option<ShapeId>; 2],
) -> Result<Template, bool> {
    let (core, body) = prove_core(heap, callee, argc, hints[0])?;
    let nested = match body.nested {
        None => None,
        Some(spec) => {
            let function = compiled(heap, core.body).ok_or(true)?;
            let realm = function_realm(heap, callee).ok_or(true)?;
            if function.module.is_some() {
                return Err(true);
            }
            // The global name is no lexical binding and an own data
            // property of the global object, and each read an own data
            // property of the object before it.
            let global_key = crate::vm::exec::compiled_key(heap, function, spec.global);
            if super::super::bindings::lexical_in(heap, modules, realm, global_key).is_some() {
                return Err(true);
            }
            let mut path = [(
                ObjId::from_parts(0, 0),
                ShapeId::from_parts(0, 0),
                0,
                Value::UNDEFINED,
            ); 1 + MAX_CALLEE_READS];
            let mut holder = heap.realm(realm).global_object;
            let keys = std::iter::once(global_key).chain(
                spec.reads[..usize::from(spec.read_count)]
                    .iter()
                    .map(|&atom| crate::vm::exec::compiled_key(heap, function, atom)),
            );
            let mut len = 0;
            let mut value = Value::UNDEFINED;
            for key in keys {
                let object = heap.objects.get(holder).ok_or(true)?;
                let shape = heap.shapes.get(object.shape).ok_or(true)?;
                if object.flags.contains(ObjectFlags::IS_EXOTIC)
                    || matches!(object.data, ObjectData::MappedArguments(_))
                    || shape.is_mutable()
                {
                    return Err(true);
                }
                let (slot, flags) = shape.find(key).ok_or(true)?;
                value = object.props()[slot];
                if flags.contains(PropFlags::ACCESSOR) || value.is_auto_native() {
                    return Err(true);
                }
                path[len] = (holder, object.shape, slot as u32, value);
                len += 1;
                holder = value.as_object().ok_or(true)?;
            }
            let (inner, inner_body) = prove_core(heap, value, usize::from(spec.argc), hints[1])?;
            if inner_body.nested.is_some() {
                return Err(true);
            }
            Some(Nested {
                lexical_epoch,
                path,
                path_len: len as u8,
                args: spec.args,
                argc: spec.argc,
                core: inner,
            })
        }
    };
    Ok(Template { core, nested })
}

fn compiled(heap: &Heap, code: BcId) -> Option<&CompiledFunc> {
    heap.bytecode.get(code)?.compiled.as_ref()
}

fn function_realm(heap: &Heap, callee: Value) -> Option<crate::value::RealmId> {
    match &heap.objects.get(callee.as_object()?)?.data {
        ObjectData::BytecodeFunction(data) => Some(data.realm),
        _ => None,
    }
}

/// The values a frame for `function` checks for past `argc` arguments.
fn needed(function: &CompiledFunc, argc: usize) -> usize {
    crate::ops::call::frame_extent(argc, function).1
}

/// The witnesses a proof collects, each object once.
struct Witnesses {
    list: [(ObjId, ShapeId); MAX_WITNESSES],
    count: usize,
}

impl Witnesses {
    fn add(&mut self, id: ObjId, shape: ShapeId) -> Option<()> {
        if !self.list[..self.count].iter().any(|&(w, _)| w == id) {
            *self.list.get_mut(self.count)? = (id, shape);
            self.count += 1;
        }
        Some(())
    }
}

/// Finds the first data property for `key` from `start` and returns its
/// holder, slot, and value. Checks up to `objects` objects with immutable
/// shapes and keeps each as a witness.
///
/// As in `forward_args::data_property`, forwarding allows ordinary objects
/// and functions. A symbol key also allows the array prototype because
/// array elements can't shadow a symbol.
fn data_property(
    heap: &Heap,
    witnesses: &mut Witnesses,
    start: ObjId,
    key: PropKey,
    objects: usize,
) -> Option<(ObjId, usize, Value)> {
    let mut current = start;
    for _ in 0..objects {
        let object = heap.objects.get(current)?;
        let array_symbol = matches!(object.data, ObjectData::Array(_))
            && matches!(key.decode(), KeyKind::Symbol(_));
        let ordinary = !object.flags.contains(ObjectFlags::IS_EXOTIC)
            && matches!(
                object.data,
                ObjectData::Ordinary { .. }
                    | ObjectData::OrdinarySpilled(_)
                    | ObjectData::BytecodeFunction(_)
                    | ObjectData::NativeFunction(_)
            );
        let shape = heap.shapes.get(object.shape)?;
        if (!ordinary && !array_symbol) || shape.is_mutable() {
            return None;
        }
        witnesses.add(current, object.shape)?;
        if let Some((slot, flags)) = shape.find(key) {
            let value = object.props()[slot];
            return (!flags.contains(PropFlags::ACCESSOR) && !value.is_auto_native())
                .then_some((current, slot, value));
        }
        current = shape.proto?;
    }
    None
}

/// Proves that setting `key` on a blank object with prototype `proto` adds
/// a property. The first matching descriptor must be writable data or the
/// chain must end. Keeps each visited object as a witness.
fn may_add(heap: &Heap, witnesses: &mut Witnesses, proto: ObjId, key: PropKey) -> Option<()> {
    heap.array_index(key).is_none().then_some(())?;
    let mut current = Some(proto);
    for _ in 0..MAX_HOPS {
        let Some(id) = current else {
            return Some(());
        };
        let object = heap.objects.get(id)?;
        let shape = heap.shapes.get(object.shape)?;
        if object.flags.contains(ObjectFlags::IS_EXOTIC)
            || matches!(object.data, ObjectData::MappedArguments(_))
            || shape.is_mutable()
        {
            return None;
        }
        witnesses.add(id, object.shape)?;
        if let Some((_, flags)) = shape.find(key) {
            return (!flags.contains(PropFlags::ACCESSOR) && flags.contains(PropFlags::WRITABLE))
                .then_some(());
        }
        current = shape.proto;
    }
    current.is_none().then_some(())
}

/// The shape ordinary adds of `keys`, in order, give an object with the
/// `start` shape, if every step already exists as a live transition.
fn final_shape(
    heap: &Heap,
    start: ShapeId,
    keys: impl Iterator<Item = PropKey>,
) -> Option<ShapeId> {
    let mut shape = start;
    for key in keys {
        let change = ShapeProp {
            key,
            flags: PropFlags::DEFAULT_DATA,
        };
        shape = heap
            .shapes
            .get(shape)?
            .find_transition(change, |target| heap.shapes.get_weak(target).is_some())?;
    }
    (!heap.shapes.get(shape)?.is_mutable()).then_some(shape)
}

/// Whether a live immutable shape is the layout the adds of `keys`, in
/// order, give a blank object with prototype `proto`.
fn layout_of(
    heap: &Heap,
    shape: ShapeId,
    proto: ObjId,
    mut keys: impl ExactSizeIterator<Item = PropKey>,
) -> bool {
    heap.shapes.get_weak(shape).is_some_and(|shape| {
        !shape.is_mutable()
            && shape.proto == Some(proto)
            && shape.props.len() == keys.len()
            && shape.props.iter().all(|prop| {
                keys.next().is_some_and(|key| {
                    *prop
                        == ShapeProp {
                            key,
                            flags: PropFlags::DEFAULT_DATA,
                        }
                })
            })
    })
}

/// Proves all conditions for one constructor except the path to any nested
/// callee.
fn prove_core(
    heap: &Heap,
    callee: Value,
    argc: usize,
    hint: Option<ShapeId>,
) -> Result<(Core, Body), bool> {
    let ctor_id = callee.as_object().ok_or(true)?;
    let ctor = heap.objects.get(ctor_id).ok_or(true)?;
    let ObjectData::BytecodeFunction(data) = &ctor.data else {
        return Err(true);
    };
    if !ctor.flags.contains(ObjectFlags::IS_CONSTRUCTOR)
        || data.is_class_constructor
        || data.is_derived_constructor
    {
        return Err(true);
    }
    let realm = data.realm;
    let function = compiled(heap, data.code).ok_or(true)?;
    if function.kind != FunctionKind::Normal {
        return Err(true);
    }
    // `new.target.prototype`, an own data property of an immutable shape.
    let ctor_shape = heap.shapes.get(ctor.shape).ok_or(true)?;
    let (proto_slot, flags) = ctor_shape
        .find(PropKey::atom(Atom::PROTOTYPE))
        .ok_or(true)?;
    if ctor_shape.is_mutable() || flags.contains(PropFlags::ACCESSOR) {
        return Err(true);
    }
    let proto = ctor.props()[proto_slot].as_object().ok_or(true)?;
    let mut witnesses = Witnesses {
        list: [(ObjId::from_parts(0, 0), ShapeId::from_parts(0, 0)); MAX_WITNESSES],
        count: 0,
    };
    let mut reads = [(ObjId::from_parts(0, 0), 0, Value::UNDEFINED); 2];
    let mut read_count = 0;
    let (body_code, forwarded) = match function.forward_arguments {
        None => {
            if function.needs_captures || function.eval.is_some() {
                return Err(true);
            }
            (data.code, None)
        }
        Some(forward) => {
            if argc > MAX_FORWARDED_ARGS || function.eval.is_some() {
                return Err(true);
            }
            let realm_data = heap.realms.get(realm).ok_or(true)?;
            // When the wrapper builds its arguments, the iterator must be
            // an own data property of the array prototype. Its value
            // doesn't matter.
            let iterator = {
                let id = heap
                    .symbol_registry
                    .well_known(crate::symbol::WellKnown::Iterator);
                heap.symbols.get(id).ok_or(true)?.key()
            };
            let (holder, _, _) =
                data_property(heap, &mut witnesses, realm_data.array_proto, iterator, 1)
                    .ok_or(true)?;
            if holder != realm_data.array_proto {
                return Err(true);
            }
            // The receiver has no properties yet. Look up `this.initialize`
            // through the next two objects.
            let key = crate::vm::exec::compiled_key(heap, function, forward.target());
            let (holder, slot, init) =
                data_property(heap, &mut witnesses, proto, key, 2).ok_or(true)?;
            reads[0] = (holder, slot as u32, init);
            let init_id = init.as_object().ok_or(true)?;
            let ObjectData::BytecodeFunction(init_data) =
                &heap.objects.get(init_id).ok_or(true)?.data
            else {
                return Err(true);
            };
            if init_data.realm != realm || init_data.is_class_constructor {
                return Err(true);
            }
            // The initializer must inherit the realm's `apply` from
            // `Function.prototype`. Adding an own `apply` causes a miss
            // because the initializer is a witness.
            let apply_key = PropKey::atom(Atom(BuiltinAtom::Apply as u32));
            let (holder, slot, apply) =
                data_property(heap, &mut witnesses, init_id, apply_key, 2).ok_or(true)?;
            if holder != realm_data.function_proto {
                return Err(true);
            }
            reads[1] = (holder, slot as u32, apply);
            read_count = 2;
            let ObjectData::NativeFunction(native) = &heap
                .objects
                .get(apply.as_object().ok_or(true)?)
                .ok_or(true)?
                .data
            else {
                return Err(true);
            };
            if native.realm != realm
                || !matches!(
                    crate::vm::exec::NativeForward::from_id(native.function.0),
                    Some(crate::vm::exec::NativeForward::Apply)
                )
            {
                return Err(true);
            }
            let init = compiled(heap, init_data.code).ok_or(true)?;
            if init.kind != FunctionKind::Normal {
                return Err(true);
            }
            // The wrapper's floor counts the capture slots its `arguments`
            // reserves.
            let floor = crate::ops::call::frame_extent(argc, function).0;
            (
                init_data.code,
                Some((floor as u32, needed(init, argc) as u32)),
            )
        }
    };
    let body_function = compiled(heap, body_code).ok_or(true)?;
    let body = recognize(body_function).ok_or(true)?;
    let keys = || {
        body.keys()
            .iter()
            .map(|&atom| crate::vm::exec::compiled_key(heap, body_function, atom))
    };
    for key in keys() {
        may_add(heap, &mut witnesses, proto, key).ok_or(true)?;
    }
    let finish = heap
        .existing_empty_shape(proto)
        .and_then(|start| final_shape(heap, start, keys()))
        .or_else(|| hint.filter(|&shape| layout_of(heap, shape, proto, keys())));
    let Some(finish) = finish else {
        #[cfg(feature = "ctor-counts")]
        crate::ctor_count::note(crate::ctor_count::Event::TemplateNoFinalShape);
        return Err(false);
    };
    let core = Core {
        ctor: ctor_id,
        ctor_shape: ctor.shape,
        proto_slot: proto_slot as u32,
        proto,
        finish,
        body: body_code,
        witnesses: witnesses.list,
        witness_count: witnesses.count as u8,
        reads,
        read_count,
        outer: needed(function, argc) as u32,
        forwarded,
        body_floor: crate::ops::call::frame_extent(argc, body_function).0 as u32,
        len: body.len,
        sources: body.sources,
    };
    Ok((core, body))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truthiness_matches_the_engine() {
        let mut engine = crate::api::JsEngine::new(crate::EngineLimits::default()).unwrap();
        engine
            .eval(
                "var values = [undefined, null, false, true, 0, -0, 1, NaN, 2.5, '', 'x', 0n, 1n, \
                 2n ** 80n, -(2n ** 80n), {}, []];",
                crate::api::EvalOptions::default(),
            )
            .unwrap();
        let heap = engine.runtime().heap();
        let global = heap.object(heap.realm(engine.default_realm()).global_object);
        let key = heap.atoms.find_str(&heap.strings, "values").unwrap();
        let (slot, _) = heap.shape(global.shape).find(key).unwrap();
        let ObjectData::Array(array) = &heap.object(global.props()[slot].as_object().unwrap()).data
        else {
            panic!("expected an array");
        };
        for &value in array.elements.iter() {
            assert_eq!(
                truthy(&heap.objects, &heap.strings, &heap.bigints, value),
                crate::ops::convert::to_boolean_value(heap, value),
                "{value:?}"
            );
        }
    }
}
