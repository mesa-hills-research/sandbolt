use sandbolt_intl::decimal::MathematicalValue;
use sandbolt_intl::number::{NumberFormat, Sink, Width};
use sandbolt_intl::plural::PluralRules;
use sandbolt_intl::relative_time::{RelativeTimePatterns, Unit};

use super::number::{
    Output, define_text, number_text, numbering_option, resolve_number_locale, resolved_locale,
    supported_locales,
};
use super::*;

#[derive(Clone, Copy, Debug)]
pub struct RelativeTimeFormatData {
    format: NumberFormat,
    locale_extension: bool,
    width: Width,
    auto: bool,
}

impl crate::gc::Trace for RelativeTimeFormatData {
    fn trace(&self, _: &crate::gc::Tracer<'_>) {}
}

pub(in crate::builtins) static RELATIVE_TIME_FORMAT: [Native; 4] = [
    Native::constructor("RelativeTimeFormat", 0, construct),
    Native::method("format", 2, format::<false>),
    Native::method("formatToParts", 2, format::<true>),
    Native::method("resolvedOptions", 0, resolved_options),
];

pub(in crate::builtins) static RELATIVE_TIME_STATICS: [Native; 1] =
    [Native::method("supportedLocalesOf", 1, supported_locales)];

fn construct<'s>(ctx: &mut ExecCtx<'_, 's>, _: Handle<'s>, args: Args<'s>) -> JsResult<Value> {
    let target = ctx
        .new_target()
        .ok_or_else(|| ctx.throw_type_error("Intl.RelativeTimeFormat requires new"))?;
    let object = new_object(ctx, Some(target), family::RELATIVE_TIME_PROTO)?;
    let names = locale_list(ctx, args.get(0))?;
    let opts = options(ctx, args.get(1), true)?;
    matcher(ctx, opts)?;
    let numbering = numbering_option(ctx, opts)?;
    let (locale, system, locale_extension) = resolve_number_locale(ctx, &names, numbering)?;
    let width = enum_option(ctx, opts, "style", Width::NAMES, Width::Long)?;
    let auto = enum_option(
        ctx,
        opts,
        "numeric",
        &[("always", false), ("auto", true)],
        false,
    )?;
    let format = NumberFormat::new(locale, system);
    initialize(
        ctx,
        object,
        RelativeTimeFormatData {
            format,
            locale_extension,
            width,
            auto,
        },
        ObjectKind::RelativeTimeFormat,
    )
}

fn receiver<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>) -> JsResult<RelativeTimeFormatData> {
    if let Some(id) = ctx.get(this).as_object()
        && let ObjectData::RelativeTimeFormat(data) = &ctx.heap().object(id).data
    {
        return Ok(***data);
    }
    Err(ctx.throw_type_error("Incompatible Intl.RelativeTimeFormat receiver"))
}

fn format<'s, const PARTS: bool>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    let data = receiver(ctx, this)?;
    let value = match args.get(0) {
        Some(arg) => convert::to_number(ctx, arg)?,
        None => f64::NAN,
    };
    let unit = match args.get(1) {
        Some(arg) => convert::to_string(ctx, arg)?,
        None => ctx.new_string("undefined")?,
    };
    if !value.is_finite() {
        return Err(ctx.throw_range_error("Relative time requires a finite number"));
    }
    let ValueKind::String(id) = ctx.get(unit).decode() else {
        unreachable!()
    };
    let unit = Unit::NAMES
        .iter()
        .find_map(|(name, unit)| {
            let units = || ctx.heap().string_units(id);
            (units().eq(name.bytes().map(u16::from))
                || units().eq(name.bytes().chain(*b"s").map(u16::from)))
            .then_some(*unit)
        })
        .ok_or_else(|| ctx.throw_range_error("Invalid relative time unit"))?;
    let patterns = RelativeTimePatterns::new(data.format.locale);
    let mut output = Output::new(PARTS);
    if data.auto
        && (-2.0..=2.0).contains(&value)
        && value.fract() == 0.0
        && let Some(literal) = patterns.relative(unit, data.width, value as i8)
    {
        output.sink(ctx).part("literal", literal)?;
        return output.finish(ctx);
    }
    let _charge = Charge::new(ctx, 4096)?;
    let mut buf = [0; 128];
    let magnitude = MathematicalValue::parse(number_text(value.abs(), &mut buf), false);
    let past = value.is_sign_negative();
    let category = data.format.with_rounded(
        &magnitude,
        ctx,
        |ctx| ctx.tick_interrupt(1024),
        |_, _, _, rounded| {
            Ok(PluralRules::new(data.format.locale, false).select(rounded.unwrap(), 0))
        },
    )?;
    let pattern = patterns.numeric(unit, data.width, past, category);
    let mut sink = output.sink(ctx);
    if let Some((before, after)) = pattern.split_once('\x01') {
        sink.part("literal", before)?;
        sink.unit = Some(unit.name());
        data.format.format(&magnitude, &mut sink)?;
        sink.unit = None;
        sink.part("literal", after)?;
    } else {
        sink.part("literal", pattern)?;
    }
    output.finish(ctx)
}

#[cfg(test)]
#[test]
fn relative_time_parts_label_only_the_number() {
    use crate::api::{EvalOptions, JsEngine};
    let mut engine = JsEngine::new(crate::EngineLimits::default()).unwrap();
    let actual = engine.eval_to_string(r#"
        const f = new Intl.RelativeTimeFormat('en-u-nu-arab', {numeric:'auto'});
        const p = f.formatToParts(1234.5, 'days');
        [f.format(-1, 'day'), p.map(x => x.value).join(''), p.map(x => x.unit || '-').join(',')].join('|')
    "#, EvalOptions::default()).unwrap();
    assert_eq!(actual, "yesterday|in ١٬٢٣٤٫٥ days|-,day,day,day,day,day,-");
}

fn resolved_options<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    _: Args<'s>,
) -> JsResult<Value> {
    let data = receiver(ctx, this)?;
    let object = ctx.new_object()?;
    let locale = resolved_locale(
        ctx,
        data.format.locale,
        data.format.system,
        data.locale_extension,
    )?;
    define(ctx, object, "locale", locale)?;
    define_text(ctx, object, "style", data.width.name())?;
    define_text(
        ctx,
        object,
        "numeric",
        if data.auto { "auto" } else { "always" },
    )?;
    define_text(ctx, object, "numberingSystem", data.format.system.name())?;
    Ok(ctx.get(object))
}
