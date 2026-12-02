use crate::ledger::TrackedBox;
use crate::object::{ModuleSourceData, ObjectData, ObjectFlags, ObjectKind};
use crate::root::{Args, ExecCtx, Handle};
use crate::symbol::WellKnown;
use crate::value::{JsResult, Value, ValueKind};

use super::family::{self, MODULE_SOURCE_CTOR, MODULE_SOURCE_PROTO, Native};

pub(super) static NATIVES: [Native; 2] = [
    Native::constructor("AbstractModuleSource", 0, construct),
    Native::getter("[Symbol.toStringTag]", tag),
];

pub(super) fn create(ctx: &mut ExecCtx<'_, '_>) -> JsResult<()> {
    let parent = ctx.realm().object_proto;
    let prototype = family::new_prototype(ctx, MODULE_SOURCE_PROTO, Some(parent))?;
    family::new_constructor(
        ctx,
        MODULE_SOURCE_CTOR,
        family::native_id(&NATIVES, 0),
        "AbstractModuleSource",
        0,
        Some(prototype),
    )?;
    let sym = ctx
        .heap()
        .symbol_registry
        .well_known(WellKnown::ToStringTag);
    let key = ctx.heap().symbols.get(sym).unwrap().key();
    super::install_accessor(
        ctx,
        prototype,
        key,
        Some((family::native_id(&NATIVES, 1), "get [Symbol.toStringTag]")),
        None,
        true,
    )
}

fn construct<'s>(ctx: &mut ExecCtx<'_, 's>, _: Handle<'s>, _: Args<'s>) -> JsResult<Value> {
    Err(ctx.throw_type_error("AbstractModuleSource cannot be constructed"))
}

fn tag<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>, _: Args<'s>) -> JsResult<Value> {
    if let ValueKind::Object(id) = ctx.get(this).decode()
        && let ObjectData::ModuleSource(data) = &ctx.heap().object(id).data
    {
        return Ok(data.class_name);
    }
    Ok(Value::UNDEFINED)
}

pub(crate) fn new_source(ctx: &mut ExecCtx<'_, '_>, class_name: &str) -> JsResult<Value> {
    let abstract_prototype = ctx.rooted_intrinsic(MODULE_SOURCE_PROTO)?;
    let prototype = ctx.new_object_with_proto(Some(abstract_prototype))?;
    let prototype = ctx.object_id(prototype)?;
    let class_name = ctx.new_string(class_name)?;
    let class_name = ctx.get(class_name);
    let object = ctx.make_object(Some(prototype), ObjectFlags::EXTENSIBLE, |ledger| {
        Ok(ObjectKind::ModuleSource(TrackedBox::new(
            ledger,
            ModuleSourceData { class_name },
        )?))
    })?;
    Ok(ctx.get(object))
}
