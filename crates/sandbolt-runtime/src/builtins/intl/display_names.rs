use sandbolt_intl::display_names::{
    DisplayLocale, NameStyle, NameType, canonical_code, canonical_language,
};

use super::*;

#[derive(Clone, Copy, Debug)]
pub struct DisplayNamesData {
    locale: DisplayLocale,
    style: NameStyle,
    kind: NameType,
    fallback: bool,
    dialect: bool,
}

impl crate::gc::Trace for DisplayNamesData {
    fn trace(&self, _: &crate::gc::Tracer<'_>) {}
}

pub(in crate::builtins) static DISPLAY_NAMES: [Native; 3] = [
    Native::constructor("DisplayNames", 2, construct),
    Native::method("of", 1, of),
    Native::method("resolvedOptions", 0, resolved_options),
];

pub(in crate::builtins) static DISPLAY_NAME_STATICS: [Native; 1] = [Native::method(
    "supportedLocalesOf",
    1,
    supported_locales_of,
)];

pub(super) fn create<'s>(ctx: &mut ExecCtx<'_, 's>, namespace: Handle<'s>) -> JsResult<()> {
    install_class(
        ctx,
        namespace,
        family::DISPLAY_NAMES_CTOR,
        family::DISPLAY_NAMES_PROTO,
        "Intl.DisplayNames",
        &DISPLAY_NAMES,
        &DISPLAY_NAME_STATICS,
    )
}

fn construct<'s>(ctx: &mut ExecCtx<'_, 's>, _: Handle<'s>, args: Args<'s>) -> JsResult<Value> {
    let target = ctx
        .new_target()
        .ok_or_else(|| ctx.throw_type_error("Intl.DisplayNames requires new"))?;
    let object = new_object(ctx, Some(target), family::DISPLAY_NAMES_PROTO)?;
    let names = locale_list(ctx, args.get(0))?;
    let options = options(ctx, args.get(1), false)?;
    matcher(ctx, options)?;
    let locale = resolve_locale(ctx, &names, DisplayLocale::lookup, DisplayLocale::fallback)?;
    let style = enum_option(
        ctx,
        options,
        "style",
        &[
            ("long", NameStyle::Long),
            ("short", NameStyle::Short),
            ("narrow", NameStyle::Narrow),
        ],
        NameStyle::Long,
    )?;
    let kind = enum_option(
        ctx,
        options,
        "type",
        &[
            ("language", Some(NameType::Language)),
            ("region", Some(NameType::Region)),
            ("script", Some(NameType::Script)),
            ("currency", Some(NameType::Currency)),
            ("calendar", Some(NameType::Calendar)),
            ("dateTimeField", Some(NameType::DateTimeField)),
        ],
        None,
    )?
    .ok_or_else(|| ctx.throw_type_error("Intl.DisplayNames requires a type"))?;
    let fallback = enum_option(
        ctx,
        options,
        "fallback",
        &[("code", true), ("none", false)],
        true,
    )?;
    let dialect = enum_option(
        ctx,
        options,
        "languageDisplay",
        &[("dialect", true), ("standard", false)],
        true,
    )?;
    initialize(
        ctx,
        object,
        DisplayNamesData {
            locale,
            style,
            kind,
            fallback,
            dialect,
        },
        ObjectKind::DisplayNames,
    )
}

fn supported_locales_of<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    _: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    supported_locales(ctx, args, DisplayLocale::lookup)
}

fn receiver<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>) -> JsResult<DisplayNamesData> {
    if let Some(id) = ctx.get(this).as_object()
        && let ObjectData::DisplayNames(data) = &ctx.heap().object(id).data
    {
        return Ok(***data);
    }
    Err(ctx.throw_type_error("Incompatible Intl.DisplayNames receiver"))
}

fn resolved_options<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    _: Args<'s>,
) -> JsResult<Value> {
    let data = receiver(ctx, this)?;
    let result = ctx.new_object()?;
    for (key, text) in [
        ("locale", data.locale.name()),
        ("style", data.style.name()),
        ("type", data.kind.name()),
        ("fallback", if data.fallback { "code" } else { "none" }),
    ] {
        let value = ctx.new_string(text)?;
        define(ctx, result, key, value)?;
    }
    if data.kind == NameType::Language {
        let value = ctx.new_string(if data.dialect { "dialect" } else { "standard" })?;
        define(ctx, result, "languageDisplay", value)?;
    }
    Ok(ctx.get(result))
}

fn of<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>, args: Args<'s>) -> JsResult<Value> {
    let data = receiver(ctx, this)?;
    let argument = args_arg(ctx, args, 0)?;
    let string = convert::to_string(ctx, argument)?;
    let ValueKind::String(string) = ctx.get(string).decode() else {
        unreachable!()
    };
    let mut code = ascii(ctx, string)?;
    if data.kind == NameType::Language {
        let _charge = scratch(ctx, code.len())?;
        let code = canonical_language(&code)
            .map_err(|_| ctx.throw_range_error("Invalid language code"))?;
        let mut units = TrackedVec::new();
        let found = data.locale.write_language_name(
            &code,
            data.style,
            data.dialect,
            data.fallback,
            |text| {
                ctx.tick_interrupt(1)?;
                ctx.allocate(|rt| units.try_reserve(&rt.heap.ledger, text.len()))?;
                for unit in text.encode_utf16() {
                    units.push_reserved(unit);
                }
                Ok(())
            },
        )?;
        return if found {
            ctx.new_utf16(&units).map(|result| ctx.get(result))
        } else {
            Ok(Value::UNDEFINED)
        };
    }
    if !canonical_code(data.kind, &mut code.0) {
        return Err(ctx.throw_range_error("Invalid display name code"));
    }
    let name = data
        .locale
        .name_for(data.kind, &code, data.style)
        .or(data.fallback.then_some(code.as_str()));
    match name {
        Some(name) => ctx.new_string(name).map(|result| ctx.get(result)),
        None => Ok(Value::UNDEFINED),
    }
}
