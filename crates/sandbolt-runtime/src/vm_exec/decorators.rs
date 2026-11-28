use sandbolt_bytecode::{
    Instruction, Opcode, Operands,
    decoration::{self, Kind},
};

use crate::atom::{Atom, PropKey};
use crate::builtins::{VM_INTERNAL_BASE, make_native_fn};
use crate::object::ObjectData;
use crate::ops::{call, convert, property};
use crate::realm::NativeFnId;
use crate::root::{Args, ExecCtx, Handle};
use crate::shape::PropFlags;
use crate::symbol::{SymbolDescription, WellKnown};
use crate::value::{JsResult, Value, ValueKind};

use super::{brand_key, define_default, define_flags, objects, replace, well_known};

pub(crate) const ADD_INITIALIZER: NativeFnId = NativeFnId(VM_INTERNAL_BASE + 35);
pub(crate) const HAS: NativeFnId = NativeFnId(VM_INTERNAL_BASE + 36);
pub(crate) const GET: NativeFnId = NativeFnId(VM_INTERNAL_BASE + 37);
pub(crate) const SET: NativeFnId = NativeFnId(VM_INTERNAL_BASE + 38);

pub(super) fn execute(ctx: &mut ExecCtx<'_, '_>, inst: Instruction) -> JsResult<()> {
    let tail = ctx.runtime.vm.stack.len();
    let Operands::Unsigned(flags) = inst.operands else {
        unreachable!()
    };
    let flags = flags as u8;
    let value = ctx.with_scope(|ctx| {
        let h = |n: usize| Handle::at(tail - n);
        match inst.opcode {
            Opcode::DecoratorStep => {
                apply(ctx, [h(8), h(7), h(6), h(5), h(4), h(3), h(2), h(1)], flags)
            }
            Opcode::DecoratorOperation => match flags {
                decoration::INITIALIZE_EXTRAS | decoration::TRANSFORM_VALUE => {
                    initialize(ctx, h(3), h(2), h(1), flags == decoration::TRANSFORM_VALUE)
                }
                decoration::MAKE_METADATA => {
                    let parent = if ctx.get(h(3)).as_object().is_some() {
                        let key = well_known(ctx, WellKnown::Metadata);
                        let parent = property::get_property(ctx, h(3), key)?;
                        if parent == Value::NULL || parent == Value::UNDEFINED {
                            None
                        } else {
                            Some(ctx.root(parent)?)
                        }
                    } else {
                        None
                    };
                    let metadata = ctx.new_object_with_proto(parent)?;
                    Ok(ctx.get(metadata))
                }
                decoration::PUBLISH_METADATA => {
                    let key = well_known(ctx, WellKnown::Metadata);
                    define_flags(
                        ctx,
                        h(3),
                        key,
                        h(1),
                        PropFlags::WRITABLE | PropFlags::CONFIGURABLE,
                    )?;
                    Ok(ctx.get(h(3)))
                }
                kind => {
                    let key = convert::to_property_key(ctx, h(2))?;
                    if kind & decoration::METHOD_PREPARED != 0 {
                        objects::define_method_property(ctx, h(3), key, h(1), kind & 3)?;
                        Ok(ctx.get(h(3)))
                    } else {
                        objects::prepare_method(ctx, h(3), key, h(1), kind)?;
                        Ok(ctx.get(h(1)))
                    }
                }
            },
            _ => unreachable!(),
        }
    })?;
    replace(ctx, usize::from(inst.opcode.info().n_pop), &[value]);
    Ok(())
}

fn apply<'s>(ctx: &mut ExecCtx<'_, 's>, operands: [Handle<'s>; 8], flags: u8) -> JsResult<Value> {
    let [
        value,
        receiver,
        decorator,
        key,
        setter,
        metadata,
        initializers,
        extra,
    ] = operands;
    let kind = decoration::Kind::from_flags(flags).expect("decoration kind");
    if !callable(ctx, ctx.get(decorator)) {
        return Err(ctx.throw_type_error("decorator is not callable"));
    }
    let context = ctx.new_object()?;
    let kind_str = ctx.new_string(match kind {
        Kind::Method => "method",
        Kind::Getter => "getter",
        Kind::Setter => "setter",
        Kind::Field => "field",
        Kind::Accessor => "accessor",
        Kind::Class => "class",
    })?;
    let kind_key = ctx.intern_str("kind")?;
    define_default(ctx, context, kind_key, kind_str)?;
    let private = flags & decoration::PRIVATE != 0;
    let name = if kind != Kind::Class {
        let access = access_object(ctx, key, setter, kind)?;
        let access_key = ctx.intern_str("access")?;
        define_default(ctx, context, access_key, access)?;
        let is_static = ctx.root(Value::bool(flags & decoration::STATIC != 0))?;
        let is_private = ctx.root(Value::bool(private))?;
        define_default(ctx, context, Atom::get("static"), is_static)?;
        define_default(ctx, context, Atom::get("private"), is_private)?;
        if private {
            private_description(ctx, key)?
        } else {
            key
        }
    } else {
        key
    };
    define_default(ctx, context, Atom::get("name"), name)?;
    let add = state_function(ctx, ADD_INITIALIZER, "addInitializer", 1, extra)?;
    let add_key = ctx.intern_str("addInitializer")?;
    define_default(ctx, context, add_key, add)?;
    let metadata_key = ctx.intern_str("metadata")?;
    define_default(ctx, context, metadata_key, metadata)?;

    let argument = if kind == Kind::Accessor {
        let pair = ctx.new_object()?;
        for key in [Atom::get("get"), Atom::get("set")] {
            let method = property::get_property(ctx, value, key)?;
            let method = ctx.root(method)?;
            define_default(ctx, pair, key, method)?;
        }
        pair
    } else {
        value
    };
    let args = ctx.args(&[argument, context])?;
    let result = call::call(ctx, decorator, receiver, args);
    property::private_write(
        ctx,
        ctx.get(add).as_object().unwrap(),
        brand_key(),
        Value::UNDEFINED,
    );
    let result = result?;
    if result == Value::UNDEFINED {
        return Ok(ctx.get(value));
    }
    if kind == Kind::Accessor {
        if result.as_object().is_none() {
            return Err(
                ctx.throw_type_error("accessor decorator must return an object or undefined")
            );
        }
        let result = ctx.root(result)?;
        for name in ["get", "set", "init"] {
            let key = ctx.intern_str(name)?;
            let method = property::get_property(ctx, result, key)?;
            if method == Value::UNDEFINED {
                continue;
            }
            let method = checked_result(ctx, method)?;
            if name == "init" {
                append(ctx, initializers, method)?;
            } else {
                define_default(ctx, value, key, method)?;
            }
        }
        return Ok(ctx.get(value));
    }
    let method = checked_result(ctx, result)?;
    if kind == Kind::Field {
        append(ctx, initializers, method)?;
        Ok(Value::UNDEFINED)
    } else {
        Ok(ctx.get(method))
    }
}

fn checked_result<'s>(ctx: &mut ExecCtx<'_, 's>, result: Value) -> JsResult<Handle<'s>> {
    if !callable(ctx, result) {
        return Err(ctx.throw_type_error("decorator replacement is not callable"));
    }
    ctx.root(result)
}

fn callable(ctx: &ExecCtx<'_, '_>, value: Value) -> bool {
    value
        .as_object()
        .is_some_and(|id| call::is_callable(ctx.heap(), id))
}

fn private_description<'s>(ctx: &mut ExecCtx<'_, 's>, key: Handle<'s>) -> JsResult<Handle<'s>> {
    let ValueKind::Symbol(id) = ctx.get(key).decode() else {
        unreachable!()
    };
    let SymbolDescription::String(name) = ctx.heap().symbols.get(id).unwrap().description else {
        unreachable!()
    };
    ctx.root(Value::string(name))
}

fn access_object<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    key: Handle<'s>,
    setter: Handle<'s>,
    kind: Kind,
) -> JsResult<Handle<'s>> {
    let access = ctx.new_object()?;
    let state = ctx.new_object()?;
    define_default(ctx, state, Atom::get("name"), key)?;
    define_default(ctx, state, Atom::get("set"), setter)?;
    let has = state_function(ctx, HAS, "", 1, state)?;
    define_default(ctx, access, Atom::get("has"), has)?;
    if kind != Kind::Setter {
        let get = state_function(ctx, GET, "", 1, state)?;
        define_default(ctx, access, Atom::get("get"), get)?;
    }
    if matches!(kind, Kind::Setter | Kind::Field | Kind::Accessor) {
        let set = state_function(ctx, SET, "", 2, state)?;
        define_default(ctx, access, Atom::get("set"), set)?;
    }
    Ok(access)
}

fn state_function<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    id: NativeFnId,
    name: &str,
    length: u32,
    state: Handle<'s>,
) -> JsResult<Handle<'s>> {
    let func = make_native_fn(ctx, id, name, length, false)?;
    property::private_define(
        ctx,
        ctx.get(func).as_object().unwrap(),
        brand_key(),
        ctx.get(state),
    )?;
    Ok(func)
}

pub(crate) fn callback<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    id: NativeFnId,
    args: Args<'s>,
) -> JsResult<Value> {
    let callee = ctx.runtime.vm.frames.last().unwrap().callee;
    let state = property::private_own(ctx, callee, brand_key()).unwrap();
    if id == ADD_INITIALIZER {
        if state == Value::UNDEFINED {
            return Err(
                ctx.throw_type_error("addInitializer may only be called while the decorator runs")
            );
        }
        let initializer = args
            .get(0)
            .filter(|arg| callable(ctx, ctx.get(*arg)))
            .ok_or_else(|| ctx.throw_type_error("initializer is not callable"))?;
        let list = ctx.root(state)?;
        append(ctx, list, initializer)?;
        return Ok(Value::UNDEFINED);
    }

    let receiver = args
        .get(0)
        .ok_or_else(|| ctx.throw_type_error("expected an object"))?;
    let object = ctx.object_id(receiver)?;
    let state = ctx.root(state)?;
    let name = property::get_property(ctx, state, Atom::get("name"))?;
    let key = ctx.root(name)?;
    let private = matches!(name.decode(), ValueKind::Symbol(sym) if ctx.heap().symbols.get(sym).unwrap().is_private);
    if !private {
        let key = convert::to_property_key(ctx, key)?;
        return match id {
            HAS => Ok(Value::bool(property::has_property(ctx, receiver, key)?)),
            GET => property::get_property(ctx, receiver, key),
            SET => {
                let value = arg_or_undefined(ctx, args, 1)?;
                property::set_property_strict(ctx, receiver, key, value, true)?;
                Ok(Value::UNDEFINED)
            }
            _ => unreachable!(),
        };
    }

    let alternate = property::get_property(ctx, state, Atom::get("set"))?;
    let accessor = alternate != Value::UNDEFINED;
    let key = if id == SET && accessor {
        let alternate = ctx.root(alternate)?;
        objects::private_key(ctx, alternate)?
    } else {
        objects::private_key(ctx, key)?
    };
    let current = property::private_own(ctx, object, key);
    if id == HAS {
        return Ok(Value::bool(current.is_some()));
    }
    let current = current
        .ok_or_else(|| ctx.throw_type_error("receiver does not have the private element"))?;
    if accessor {
        let method = ctx.root(current)?;
        let args = if id == SET {
            let value = arg_or_undefined(ctx, args, 1)?;
            ctx.args(&[value])?
        } else {
            Args::empty()
        };
        let result = call::call(ctx, method, receiver, args)?;
        Ok(if id == SET { Value::UNDEFINED } else { result })
    } else if id == GET {
        Ok(current)
    } else {
        let value = args.get(1).map_or(Value::UNDEFINED, |arg| ctx.get(arg));
        property::private_write(ctx, object, key, value);
        Ok(Value::UNDEFINED)
    }
}

fn arg_or_undefined<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    args: Args<'s>,
    index: usize,
) -> JsResult<Handle<'s>> {
    match args.get(index) {
        Some(arg) => Ok(arg),
        None => ctx.root(Value::UNDEFINED),
    }
}

fn append<'s>(ctx: &mut ExecCtx<'_, 's>, list: Handle<'s>, item: Handle<'s>) -> JsResult<()> {
    let list_id = ctx.get(list).as_object().unwrap();
    let ObjectData::Array(array) = &ctx.heap().object(list_id).data else {
        unreachable!()
    };
    let length = array.length;
    let key = match PropKey::index(length) {
        Some(key) => key,
        None => ctx.intern_str(&length.to_string())?,
    };
    define_default(ctx, list, key, item)
}

fn initialize<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    value: Handle<'s>,
    receiver: Handle<'s>,
    list: Handle<'s>,
    transform: bool,
) -> JsResult<Value> {
    let list_id = ctx.get(list).as_object().unwrap();
    let ObjectData::Array(array) = &ctx.heap().object(list_id).data else {
        unreachable!()
    };
    let length = array.length;
    let list = ctx.get(list);
    let receiver = ctx.get(receiver);
    let value = ctx.mut_root(ctx.get(value))?;
    for index in 0..length {
        ctx.check_interrupt()?;
        let index = if transform { length - index - 1 } else { index };
        let current = ctx.get(value.handle());
        let result = ctx.with_scope(|ctx| {
            let list = ctx.root(list)?;
            let receiver = ctx.root(receiver)?;
            let key = match PropKey::index(index) {
                Some(key) => key,
                None => ctx.intern_str(&index.to_string())?,
            };
            let method = property::get_property(ctx, list, key)?;
            let method = ctx.root(method)?;
            let args = if transform {
                let current = ctx.root(current)?;
                ctx.args(&[current])?
            } else {
                Args::empty()
            };
            call::call(ctx, method, receiver, args)
        })?;
        if transform {
            ctx.set(&value, result);
        }
    }
    Ok(ctx.get(value.handle()))
}
