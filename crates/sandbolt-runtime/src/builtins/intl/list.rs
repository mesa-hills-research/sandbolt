use sandbolt_intl::{ListLocale, ListPart, ListPattern, ListStyle, ListType};

use super::super::coll_weak::iterable::IteratorRecord;
use super::*;

#[derive(Clone, Copy, Debug)]
pub struct ListFormatData {
    locale: ListLocale,
    kind: ListType,
    style: ListStyle,
}

impl crate::gc::Trace for ListFormatData {
    fn trace(&self, _: &crate::gc::Tracer<'_>) {}
}

pub(in crate::builtins) static LIST_FORMAT: [Native; 4] = [
    Native::constructor("ListFormat", 0, construct),
    Native::method("format", 1, format::<false>),
    Native::method("formatToParts", 1, format::<true>),
    Native::method("resolvedOptions", 0, resolved_options),
];

pub(in crate::builtins) static LIST_STATICS: [Native; 1] =
    [Native::method("supportedLocalesOf", 1, supported_locales)];

fn construct<'s>(ctx: &mut ExecCtx<'_, 's>, _: Handle<'s>, args: Args<'s>) -> JsResult<Value> {
    let target = ctx
        .new_target()
        .ok_or_else(|| ctx.throw_type_error("Intl.ListFormat requires new"))?;
    let object = new_object(ctx, Some(target), family::LIST_FORMAT_PROTO)?;
    let names = locale_list(ctx, args.get(0))?;
    let options = options(ctx, args.get(1), false)?;
    matcher(ctx, options)?;
    let locale = resolve_locale(ctx, &names, ListLocale::lookup, ListLocale::fallback)?;
    let kind = enum_option(
        ctx,
        options,
        "type",
        &[
            ("conjunction", ListType::Conjunction),
            ("disjunction", ListType::Disjunction),
            ("unit", ListType::Unit),
        ],
        ListType::Conjunction,
    )?;
    let style = enum_option(
        ctx,
        options,
        "style",
        &[
            ("long", ListStyle::Long),
            ("short", ListStyle::Short),
            ("narrow", ListStyle::Narrow),
        ],
        ListStyle::Long,
    )?;
    initialize(
        ctx,
        object,
        ListFormatData {
            locale,
            kind,
            style,
        },
        ObjectData::ListFormat,
    )
}

fn supported_locales<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    _: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    let names = locale_list(ctx, args.get(0))?;
    let options = options(ctx, args.get(1), true)?;
    matcher(ctx, options)?;
    let result = ctx.new_array()?;
    let output = ctx.get(result);
    let mut index = 0;
    for name in names.iter() {
        if match_name(ctx, name, ListLocale::lookup)?.is_some() {
            ctx.with_scope(|ctx| {
                let result = ctx.root(output)?;
                let value = ctx.new_string(name)?;
                array_push(ctx, result, index, value)
            })?;
            index += 1;
        }
    }
    Ok(output)
}

fn receiver<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>) -> JsResult<ListFormatData> {
    if let Some(id) = ctx.get(this).as_object()
        && let ObjectData::ListFormat(data) = &ctx.heap().object(id).data
    {
        return Ok(**data);
    }
    Err(ctx.throw_type_error("Incompatible Intl.ListFormat receiver"))
}

fn resolved_options<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    _: Args<'s>,
) -> JsResult<Value> {
    let data = receiver(ctx, this)?;
    let result = ctx.new_object()?;
    let locale = Locale::parse(data.locale.name())
        .expect("CLDR list locale")
        .base_name();
    for (key, value) in [
        ("locale", locale.as_str()),
        ("type", data.kind.name()),
        ("style", data.style.name()),
    ] {
        let value = ctx.new_string(value)?;
        define(ctx, result, key, value)?;
    }
    Ok(ctx.get(result))
}

fn string_list<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    input: Option<Handle<'s>>,
) -> JsResult<(Handle<'s>, u32)> {
    let list = ctx.new_array()?;
    let Some(input) = input.filter(|&input| ctx.get(input) != Value::UNDEFINED) else {
        return Ok((list, 0));
    };
    let iterator = IteratorRecord::from_iterable(ctx, input)?;
    let mut len = 0u32;
    let value = ctx.get(list);
    while iterator.with_scope(ctx, |ctx, iter| {
        ctx.tick_interrupt(1)?;
        let Some(item) = iter.step(ctx)? else {
            return Ok(false);
        };
        let result = if !matches!(ctx.get(item).decode(), ValueKind::String(_)) {
            Err(ctx.throw_type_error("List elements must be strings"))
        } else if let Some(next) = len.checked_add(1) {
            let list = ctx.root(value)?;
            array_push(ctx, list, len, item)?;
            len = next;
            Ok(())
        } else {
            Err(ctx.throw_range_error("List has too many elements"))
        };
        iter.close_on_throw(ctx, result)?;
        Ok(true)
    })? {}
    Ok((list, len))
}

#[derive(Clone, Copy)]
enum Piece {
    Group(u32),
    Element(u32),
    Literal(&'static str),
}

fn element<'s>(ctx: &mut ExecCtx<'_, 's>, list: Handle<'s>, index: u32) -> JsResult<Value> {
    let key = index_key(ctx, u64::from(index))?;
    property::get_property(ctx, list, key)
}

fn pattern<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    data: ListFormatData,
    list: Handle<'s>,
    i: u32,
    len: u32,
) -> JsResult<ListPattern> {
    let part = if len == 2 {
        ListPart::Pair
    } else if i + 1 == len {
        ListPart::End
    } else if i == 1 {
        ListPart::Start
    } else {
        ListPart::Middle
    };
    let pattern = data.locale.pattern(data.kind, data.style, part);
    let value = element(ctx, list, i)?;
    let ValueKind::String(id) = value.decode() else {
        unreachable!()
    };
    Ok(pattern.for_following(data.locale, ctx.heap().string_units(id)))
}

fn format<'s, const PARTS: bool>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    let data = receiver(ctx, this)?;
    let (list, len) = string_list(ctx, args.get(0))?;
    let result = if PARTS { Some(ctx.new_array()?) } else { None };
    let result = result.map(|r| ctx.get(r));
    let list = ctx.get(list);
    let mut pieces = TrackedVec::new();
    let mut units = TrackedVec::new();
    let mut parts_len = 0u32;
    if len != 0 {
        ctx.allocate(|runtime| pieces.try_reserve(&runtime.heap.ledger, 1))?;
        pieces.push_reserved(Piece::Group(len - 1));
    }
    while let Some(piece) = pieces.pop() {
        ctx.tick_interrupt(1)?;
        ctx.with_scope(|ctx| {
            let list = ctx.root(list)?;
            match piece {
                Piece::Group(i) if i > 0 => {
                    let ListPattern(before, between, after, reversed) =
                        pattern(ctx, data, list, i, len)?;
                    let left = Piece::Group(i - 1);
                    let right = Piece::Element(i);
                    let (first, second) = if reversed {
                        (right, left)
                    } else {
                        (left, right)
                    };
                    ctx.allocate(|runtime| pieces.try_reserve(&runtime.heap.ledger, 5))?;
                    for next in [
                        Piece::Literal(after),
                        second,
                        Piece::Literal(between),
                        first,
                        Piece::Literal(before),
                    ] {
                        if !matches!(next, Piece::Literal("")) {
                            pieces.push_reserved(next);
                        }
                    }
                }
                Piece::Group(i) | Piece::Element(i) => {
                    let value = element(ctx, list, i)?;
                    if let Some(result) = result {
                        if !units.is_empty() {
                            let literal = ctx.new_utf16(&units)?;
                            push_part(ctx, result, &mut parts_len, "literal", ctx.get(literal))?;
                            units.clear();
                        }
                        push_part(ctx, result, &mut parts_len, "element", value)?;
                    } else {
                        append_element(ctx, &mut units, value)?;
                    }
                }
                Piece::Literal(text) => {
                    ctx.allocate(|runtime| units.try_reserve(&runtime.heap.ledger, text.len()))?;
                    for unit in text.encode_utf16() {
                        units.push_reserved(unit);
                    }
                }
            }
            Ok(())
        })?;
    }
    if let Some(result) = result {
        if !units.is_empty() {
            let literal = ctx.new_utf16(&units)?;
            push_part(ctx, result, &mut parts_len, "literal", ctx.get(literal))?;
        }
        Ok(result)
    } else {
        let value = ctx.new_utf16(&units)?;
        Ok(ctx.get(value))
    }
}

fn append_element(
    ctx: &mut ExecCtx<'_, '_>,
    units: &mut TrackedVec<u16>,
    value: Value,
) -> JsResult<()> {
    let ValueKind::String(id) = value.decode() else {
        unreachable!()
    };
    let size = ctx.heap().string(id).len();
    ctx.tick_interrupt(size)?;
    ctx.allocate(|runtime| units.try_reserve(&runtime.heap.ledger, size as usize))?;
    for unit in ctx.heap().string_units(id) {
        units.push_reserved(unit);
    }
    Ok(())
}

fn push_part(
    ctx: &mut ExecCtx<'_, '_>,
    result: Value,
    index: &mut u32,
    kind: &str,
    value: Value,
) -> JsResult<()> {
    let next = index
        .checked_add(1)
        .ok_or_else(|| ctx.throw_range_error("List has too many parts"))?;
    let result = ctx.root(result)?;
    let value = ctx.root(value)?;
    let part = ctx.new_object()?;
    let kind = ctx.new_string(kind)?;
    define(ctx, part, "type", kind)?;
    define(ctx, part, "value", value)?;
    array_push(ctx, result, *index, part)?;
    *index = next;
    Ok(())
}
