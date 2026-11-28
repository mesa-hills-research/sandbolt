use super::*;

#[derive(Clone, Copy, Debug)]
pub struct LocaleData(pub(super) StrId);

impl crate::gc::Trace for LocaleData {
    fn trace(&self, tracer: &crate::gc::Tracer<'_>) {
        self.0.trace(tracer);
    }
}

pub(in crate::builtins) static LOCALE: [Native; 23] = [
    Native::constructor("Locale", 1, construct),
    Native::getter("baseName", base_name),
    Native::getter("calendar", extension::<0>),
    Native::getter("caseFirst", extension::<1>),
    Native::getter("collation", extension::<2>),
    Native::getter("firstDayOfWeek", extension::<3>),
    Native::getter("hourCycle", extension::<4>),
    Native::getter("language", language),
    Native::getter("numberingSystem", extension::<5>),
    Native::getter("numeric", numeric),
    Native::getter("region", region),
    Native::getter("script", script),
    Native::getter("variants", variants),
    Native::method("getCalendars", 0, info_array::<0>),
    Native::method("getCollations", 0, info_array::<1>),
    Native::method("getHourCycles", 0, info_array::<2>),
    Native::method("getNumberingSystems", 0, info_array::<3>),
    Native::method("getTextInfo", 0, text_info),
    Native::method("getTimeZones", 0, time_zones),
    Native::method("getWeekInfo", 0, week_info),
    Native::method("maximize", 0, likely::<true>),
    Native::method("minimize", 0, likely::<false>),
    Native::method("toString", 0, to_string),
];

fn construct<'s>(ctx: &mut ExecCtx<'_, 's>, _: Handle<'s>, args: Args<'s>) -> JsResult<Value> {
    let target = ctx
        .new_target()
        .ok_or_else(|| ctx.throw_type_error("Intl.Locale requires new"))?;
    let instance = new_object(ctx, Some(target), family::LOCALE_PROTO)?;
    let input = args
        .get(0)
        .ok_or_else(|| ctx.throw_type_error("Expected a locale identifier"))?;
    let id = tag(ctx, input)?;
    let opts = options(ctx, args.get(1), true)?;
    let Charged(mut locale, _charge) = parse(ctx, id)?;
    if let Some(value) = option_text(ctx, opts, "language")? {
        locale
            .set_language(&value)
            .map_err(|_| ctx.throw_range_error("Invalid locale language"))?;
    }
    if let Some(value) = option_text(ctx, opts, "script")? {
        locale
            .set_script(&value)
            .map_err(|_| ctx.throw_range_error("Invalid locale script"))?;
    }
    if let Some(value) = option_text(ctx, opts, "region")? {
        locale
            .set_region(&value)
            .map_err(|_| ctx.throw_range_error("Invalid locale region"))?;
    }
    let variants = option_text(ctx, opts, "variants")?;
    let _variants_charge = if let Some(value) = variants {
        let charge = scratch(ctx, value.len())?;
        locale
            .set_variants(&value)
            .map_err(|_| ctx.throw_range_error("Invalid locale variants"))?;
        Some(charge)
    } else {
        None
    };
    locale.canonicalize_base();
    let _calendar_charge = type_option(ctx, opts, &mut locale, "calendar", "ca")?;
    let _collation_charge = type_option(ctx, opts, &mut locale, "collation", "co")?;
    let first_day = option_text(ctx, opts, "firstDayOfWeek")?;
    let _first_day_charge = if let Some(value) = first_day {
        let charge = scratch(ctx, value.len())?;
        let day = match value.as_str() {
            "1" => "mon",
            "2" => "tue",
            "3" => "wed",
            "4" => "thu",
            "5" => "fri",
            "6" => "sat",
            "0" | "7" => "sun",
            _ => &value,
        };
        set_type(ctx, &mut locale, "fw", day)?;
        Some(charge)
    } else {
        None
    };
    if let Some(cycle) = enum_option(
        ctx,
        opts,
        "hourCycle",
        &[
            ("h11", Some("h11")),
            ("h12", Some("h12")),
            ("h23", Some("h23")),
            ("h24", Some("h24")),
        ],
        None,
    )? {
        set_type(ctx, &mut locale, "hc", cycle)?;
    }
    if let Some(first) = enum_option(
        ctx,
        opts,
        "caseFirst",
        &[
            ("upper", Some("upper")),
            ("lower", Some("lower")),
            ("false", Some("false")),
        ],
        None,
    )? {
        set_type(ctx, &mut locale, "kf", first)?;
    }
    if let Some(numeric) = option(ctx, opts, "numeric")? {
        let value = if convert::to_boolean(ctx, numeric) {
            "true"
        } else {
            "false"
        };
        set_type(ctx, &mut locale, "kn", value)?;
    }
    let _numbering_charge = type_option(ctx, opts, &mut locale, "numberingSystem", "nu")?;
    initialize_locale(ctx, instance, &locale)
}

fn type_option<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    options: Option<Handle<'s>>,
    locale: &mut Locale,
    key: &str,
    extension: &'static str,
) -> JsResult<Option<Charge>> {
    let Some(value) = option_text(ctx, options, key)? else {
        return Ok(None);
    };
    let charge = scratch(ctx, value.len())?;
    set_type(ctx, locale, extension, &value)?;
    Ok(Some(charge))
}

fn set_type(
    ctx: &mut ExecCtx<'_, '_>,
    locale: &mut Locale,
    key: &'static str,
    value: &str,
) -> JsResult<()> {
    locale
        .set_keyword(key, value)
        .map_err(|_| ctx.throw_range_error("Invalid locale extension type"))
}

fn initialize_locale<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    object: Handle<'s>,
    locale: &Locale,
) -> JsResult<Value> {
    let text = ctx.new_string(&locale.to_string())?;
    let ValueKind::String(id) = ctx.get(text).decode() else {
        unreachable!()
    };
    initialize(ctx, object, LocaleData(id), ObjectData::Locale)
}

fn receiver<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>) -> JsResult<StrId> {
    if let Some(id) = ctx.get(this).as_object()
        && let ObjectData::Locale(locale) = &ctx.heap().object(id).data
    {
        return Ok(locale.0);
    }
    Err(ctx.throw_type_error("Incompatible Intl.Locale receiver"))
}

fn locale<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>) -> JsResult<Charged<Locale>> {
    let id = receiver(ctx, this)?;
    parse(ctx, id)
}

fn string(ctx: &mut ExecCtx<'_, '_>, text: Option<&str>) -> JsResult<Value> {
    match text {
        Some(text) => {
            let s = ctx.new_string(text)?;
            Ok(ctx.get(s))
        }
        None => Ok(Value::UNDEFINED),
    }
}

fn to_string<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>, _: Args<'s>) -> JsResult<Value> {
    receiver(ctx, this).map(Value::string)
}

fn base_name<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>, _: Args<'s>) -> JsResult<Value> {
    let locale = locale(ctx, this)?;
    string(ctx, Some(&locale.base_name()))
}

fn language<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>, _: Args<'s>) -> JsResult<Value> {
    let locale = locale(ctx, this)?;
    string(ctx, Some(locale.language()))
}

fn script<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>, _: Args<'s>) -> JsResult<Value> {
    let locale = locale(ctx, this)?;
    string(ctx, locale.script())
}

fn region<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>, _: Args<'s>) -> JsResult<Value> {
    let locale = locale(ctx, this)?;
    string(ctx, locale.region())
}

fn variants<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>, _: Args<'s>) -> JsResult<Value> {
    let locale = locale(ctx, this)?;
    let variants = locale.variants().collect::<Vec<_>>().join("-");
    string(ctx, (!variants.is_empty()).then_some(&variants))
}

fn extension<'s, const KEY: usize>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    _: Args<'s>,
) -> JsResult<Value> {
    let locale = locale(ctx, this)?;
    string(
        ctx,
        locale.keyword(["ca", "kf", "co", "fw", "hc", "nu"][KEY]),
    )
}

fn numeric<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>, _: Args<'s>) -> JsResult<Value> {
    let locale = locale(ctx, this)?;
    Ok(Value::bool(locale.keyword("kn") == Some("")))
}

fn likely<'s, const MAX: bool>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    _: Args<'s>,
) -> JsResult<Value> {
    let Charged(mut locale, _charge) = locale(ctx, this)?;
    if MAX {
        locale.maximize();
    } else {
        locale.minimize();
    }
    let object = new_object(ctx, None, family::LOCALE_PROTO)?;
    initialize_locale(ctx, object, &locale)
}

fn info_array<'s, const TYPE: usize>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    _: Args<'s>,
) -> JsResult<Value> {
    let locale = locale(ctx, this)?;
    let result = match TYPE {
        0 => string_array(ctx, locale.calendars())?,
        1 => string_array(ctx, locale.collations())?,
        2 => string_array(ctx, locale.hour_cycles())?,
        _ => string_array(ctx, std::iter::once(locale.numbering_system()))?,
    };
    Ok(ctx.get(result))
}

fn time_zones<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>, _: Args<'s>) -> JsResult<Value> {
    let locale = locale(ctx, this)?;
    let Some(zones) = locale.time_zones() else {
        return Ok(Value::UNDEFINED);
    };
    let array = string_array(ctx, zones.iter().copied())?;
    Ok(ctx.get(array))
}

fn text_info<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>, _: Args<'s>) -> JsResult<Value> {
    let locale = locale(ctx, this)?;
    let direction = string(ctx, locale.direction())?;
    let direction = ctx.root(direction)?;
    let result = ctx.new_object()?;
    define(ctx, result, "direction", direction)?;
    Ok(ctx.get(result))
}

fn week_info<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>, _: Args<'s>) -> JsResult<Value> {
    let locale = locale(ctx, this)?;
    let (first, days) = locale.week();
    let first = ctx.root(Value::int32(i32::from(first)))?;
    let result = ctx.new_object()?;
    define(ctx, result, "firstDay", first)?;
    let weekend = ctx.new_array()?;
    for (i, day) in days.enumerate() {
        let day = ctx.root(Value::int32(i32::from(day)))?;
        array_push(ctx, weekend, i as u32, day)?;
    }
    define(ctx, result, "weekend", weekend)?;
    Ok(ctx.get(result))
}
