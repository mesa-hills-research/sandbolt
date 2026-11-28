use sandbolt_intl::decimal::{Decimal, MathematicalValue, RoundingMode};
use sandbolt_intl::duration::Clock;
use sandbolt_intl::number::{Grouping, NumberFormat, SignDisplay, Style, Unit, Width};
use sandbolt_intl::{ListLocale, ListPart, ListPattern, ListStyle, ListType};

use super::number::{
    Output, define_text, number_option, numbering_option, resolve_number_locale, resolved_locale,
    supported_locales,
};
use super::*;

const FIELDS: [(&str, &str, &str); 10] = [
    ("years", "yearsDisplay", "year"),
    ("months", "monthsDisplay", "month"),
    ("weeks", "weeksDisplay", "week"),
    ("days", "daysDisplay", "day"),
    ("hours", "hoursDisplay", "hour"),
    ("minutes", "minutesDisplay", "minute"),
    ("seconds", "secondsDisplay", "second"),
    ("milliseconds", "millisecondsDisplay", "millisecond"),
    ("microseconds", "microsecondsDisplay", "microsecond"),
    ("nanoseconds", "nanosecondsDisplay", "nanosecond"),
];
const HOUR: usize = 4;
const MINUTE: usize = 5;
const SECOND: usize = 6;
const FRACTION_SCALE: i128 = 1_000_000_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum UnitStyle {
    Long,
    Short,
    Narrow,
    Numeric,
    TwoDigit,
    Fractional,
    Unspecified,
}

impl UnitStyle {
    const NAMES: &[(&str, Self)] = &[
        ("long", Self::Long),
        ("short", Self::Short),
        ("narrow", Self::Narrow),
        ("numeric", Self::Numeric),
        ("2-digit", Self::TwoDigit),
    ];

    fn name(self) -> &'static str {
        if self == Self::Fractional {
            "numeric"
        } else {
            Self::NAMES[self as usize].0
        }
    }
    fn numeric(self) -> bool {
        matches!(self, Self::Numeric | Self::TwoDigit)
    }
    fn width(self) -> Width {
        match self {
            Self::Long => Width::Long,
            Self::Short => Width::Short,
            Self::Narrow => Width::Narrow,
            _ => unreachable!(),
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct UnitOptions {
    style: UnitStyle,
    always: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct DurationFormatData {
    format: NumberFormat,
    clock: Clock,
    list: ListLocale,
    locale_extension: bool,
    style: ListStyle,
    digital: bool,
    units: [UnitOptions; 10],
    fraction_digits: Option<u8>,
}

impl crate::gc::Trace for DurationFormatData {
    fn trace(&self, _: &crate::gc::Tracer<'_>) {}
}

pub(in crate::builtins) static DURATION_FORMAT: [Native; 4] = [
    Native::constructor("DurationFormat", 0, construct),
    Native::method("format", 1, format::<false>),
    Native::method("formatToParts", 1, format::<true>),
    Native::method("resolvedOptions", 0, resolved_options),
];

pub(in crate::builtins) static DURATION_STATICS: [Native; 1] =
    [Native::method("supportedLocalesOf", 1, supported_locales)];

fn construct<'s>(ctx: &mut ExecCtx<'_, 's>, _: Handle<'s>, args: Args<'s>) -> JsResult<Value> {
    let target = ctx
        .new_target()
        .ok_or_else(|| ctx.throw_type_error("Intl.DurationFormat requires new"))?;
    let object = new_object(ctx, Some(target), family::DURATION_FORMAT_PROTO)?;
    let data = read_options(ctx, args)?;
    initialize(ctx, object, data, ObjectData::DurationFormat)
}

fn read_options<'s>(ctx: &mut ExecCtx<'_, 's>, args: Args<'s>) -> JsResult<DurationFormatData> {
    let names = locale_list(ctx, args.get(0))?;
    let opts = options(ctx, args.get(1), false)?;
    matcher(ctx, opts)?;
    let numbering = numbering_option(ctx, opts)?;
    let (locale, system, locale_extension) = resolve_number_locale(ctx, &names, numbering)?;
    let style = enum_option(
        ctx,
        opts,
        "style",
        &[("long", 0), ("short", 1), ("narrow", 2), ("digital", 3)],
        1,
    )?;
    let digital = style == 3;
    let (style, base) = match style {
        0 => (ListStyle::Long, UnitStyle::Long),
        2 => (ListStyle::Narrow, UnitStyle::Narrow),
        _ => (ListStyle::Short, UnitStyle::Short),
    };
    let mut units = [UnitOptions {
        style: base,
        always: false,
    }; 10];
    let clock = Clock::new(locale);
    let mut previous = None;
    for (i, &(unit, display, _)) in FIELDS.iter().enumerate() {
        let max_styles = if i < HOUR {
            3
        } else if i <= SECOND {
            5
        } else {
            4
        };
        let chosen = enum_option(
            ctx,
            opts,
            unit,
            &UnitStyle::NAMES[..max_styles],
            UnitStyle::Unspecified,
        )?;
        let chosen = (chosen != UnitStyle::Unspecified).then_some(chosen);
        let follows_numeric = previous.is_some_and(UnitStyle::numeric);
        let follows_fractional = previous == Some(UnitStyle::Fractional);
        let mut always =
            chosen.is_some() || ((digital || follows_numeric) && (HOUR..=SECOND).contains(&i));
        let mut unit_style = chosen.unwrap_or({
            if i >= HOUR && (digital || follows_numeric || follows_fractional) {
                UnitStyle::Numeric
            } else {
                base
            }
        });
        if i > SECOND && unit_style == UnitStyle::Numeric {
            unit_style = UnitStyle::Fractional;
            always = false;
        }
        always = enum_option(
            ctx,
            opts,
            display,
            &[("auto", false), ("always", true)],
            always,
        )?;
        if (unit_style == UnitStyle::Fractional && always)
            || (follows_fractional && unit_style != UnitStyle::Fractional)
            || (follows_numeric && !unit_style.numeric() && unit_style != UnitStyle::Fractional)
        {
            return Err(ctx.throw_range_error("Conflicting duration unit styles"));
        }
        if (i == HOUR && unit_style.numeric() && clock.hour_width == 2)
            || ((i == MINUTE || i == SECOND) && follows_numeric)
        {
            unit_style = UnitStyle::TwoDigit;
        }
        if i >= HOUR {
            previous = Some(unit_style);
        }
        units[i] = UnitOptions {
            style: unit_style,
            always,
        };
    }
    let fraction = option(ctx, opts, "fractionalDigits")?;
    let fraction_digits = number_option(ctx, fraction, 0, 9)?.map(|n| n as u8);
    let format = NumberFormat::new(locale, system);
    let data_name = locale.data_name();
    let _charge = scratch(ctx, data_name.len())?;
    let list =
        ListLocale::lookup(&Locale::parse(data_name).unwrap()).unwrap_or_else(ListLocale::fallback);
    Ok(DurationFormatData {
        format,
        clock,
        list,
        locale_extension,
        style,
        digital,
        units,
        fraction_digits,
    })
}

fn receiver<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>) -> JsResult<DurationFormatData> {
    if let Some(id) = ctx.get(this).as_object()
        && let ObjectData::DurationFormat(data) = &ctx.heap().object(id).data
    {
        return Ok(**data);
    }
    Err(ctx.throw_type_error("Incompatible Intl.DurationFormat receiver"))
}

struct Sign {
    negative: bool,
    first: bool,
}

impl DurationFormatData {
    fn fractional_value(self, fields: &[i128; 10]) -> i128 {
        let mut scale = FRACTION_SCALE;
        let mut result = 0;
        for (i, field) in fields.iter().enumerate().skip(SECOND + 1) {
            if self.units[i].style == UnitStyle::Fractional {
                scale /= 1000;
                result += field * scale;
            }
        }
        result
    }

    fn number(
        self,
        position: usize,
        value: i128,
        fraction: bool,
        sign: &mut Sign,
        output: &mut Output,
        ctx: &mut ExecCtx<'_, '_>,
    ) -> JsResult<()> {
        let mut nf = self.format;
        let unit = FIELDS[position].2;
        let style = self.units[position].style;
        if style.numeric() {
            nf.grouping = Grouping::Never;
            nf.digits.min_integer = if style == UnitStyle::TwoDigit { 2 } else { 1 };
        } else {
            nf.style = Style::Unit {
                unit: Unit::parse(unit).unwrap(),
                width: style.width(),
            };
        }
        nf.digits.fraction = if fraction {
            Some(self.fraction_digits.map_or((0, 9), |n| (n, n)))
        } else {
            Some((0, 0))
        };
        nf.digits.mode = RoundingMode::Trunc;
        nf.sign = if sign.first {
            SignDisplay::Auto
        } else {
            SignDisplay::Never
        };
        sign.first = false;
        let mut bytes = [0; 39];
        let value = Decimal::from_scaled(
            value,
            if fraction { -9 } else { 0 },
            sign.negative,
            &mut bytes,
        );
        let mut sink = output.sink(ctx);
        sink.unit = Some(unit);
        nf.format(&MathematicalValue::Finite(value), &mut sink)
    }

    fn clock(
        self,
        fields: &[i128; 10],
        start: usize,
        sign: &mut Sign,
        output: &mut Output,
        ctx: &mut ExecCtx<'_, '_>,
    ) -> JsResult<()> {
        let seconds = fields[SECOND] * FRACTION_SCALE + self.fractional_value(fields);
        let hours = start == HOUR && (fields[HOUR] != 0 || self.units[HOUR].always);
        let seconds_show = seconds != 0 || self.units[SECOND].always;
        let minutes = start <= MINUTE
            && ((hours && seconds_show) || fields[MINUTE] != 0 || self.units[MINUTE].always);
        if hours {
            self.number(HOUR, fields[HOUR], false, sign, output, ctx)?;
        }
        if minutes {
            if hours {
                output.literal(ctx, self.clock.hour_minute_separator)?;
            }
            self.number(MINUTE, fields[MINUTE], false, sign, output, ctx)?;
        }
        if seconds_show {
            if minutes {
                output.literal(ctx, self.clock.minute_second_separator)?;
            }
            self.number(SECOND, seconds, true, sign, output, ctx)?;
        }
        Ok(())
    }
}

fn format<'s, const PARTS: bool>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    let data = receiver(ctx, this)?;
    let value = args
        .get(0)
        .ok_or_else(|| ctx.throw_type_error("Expected a duration object"))?;
    let fields = super::super::temporal::duration_for_intl(ctx, value)?;
    format_fields::<PARTS>(ctx, data, fields)
}

pub(in crate::builtins) fn locale_string<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    args: Args<'s>,
    fields: [i128; 10],
) -> JsResult<Value> {
    let data = read_options(ctx, args)?;
    format_fields::<false>(ctx, data, fields)
}

fn format_fields<const PARTS: bool>(
    ctx: &mut ExecCtx<'_, '_>,
    data: DurationFormatData,
    fields: [i128; 10],
) -> JsResult<Value> {
    let mut sign = Sign {
        negative: fields.iter().any(|&n| n < 0),
        first: true,
    };
    let mut segments: [Option<Output>; 10] = std::array::from_fn(|_| None);
    let mut length = 0;
    let _charge = Charge::new(ctx, 4096)?;
    for (i, field) in fields.iter().enumerate() {
        let unit = data.units[i];
        let mut output = Output::new(PARTS);
        let numeric = unit.style.numeric();
        let fraction = data
            .units
            .get(i + 1)
            .is_some_and(|next| next.style == UnitStyle::Fractional);
        if numeric {
            data.clock(&fields, i, &mut sign, &mut output, ctx)?;
        } else {
            let value = if fraction {
                field * FRACTION_SCALE + data.fractional_value(&fields)
            } else {
                *field
            };
            if unit.always || value != 0 {
                data.number(i, value, fraction, &mut sign, &mut output, ctx)?;
            }
        }
        if !output.text().is_empty() {
            segments[length] = Some(output);
            length += 1;
        }
        if numeric || fraction {
            break;
        }
    }
    let mut output = Output::new(PARTS);
    append_list(ctx, data, &segments[..length], 0, &mut output)?;
    output.finish(ctx)
}

fn append_list(
    ctx: &mut ExecCtx<'_, '_>,
    data: DurationFormatData,
    segments: &[Option<Output>],
    depth: usize,
    output: &mut Output,
) -> JsResult<()> {
    let len = segments.len();
    if len == 0 {
        return Ok(());
    }
    let last = segments[len - 1].as_ref().unwrap();
    if len == 1 {
        return output.append(ctx, last);
    }
    let part = if len == 2 && depth == 0 {
        ListPart::Pair
    } else if depth == 0 {
        ListPart::End
    } else if len == 2 {
        ListPart::Start
    } else {
        ListPart::Middle
    };
    let ListPattern(before, between, after, reverse) =
        data.list.pattern(ListType::Unit, data.style, part);
    output.literal(ctx, before)?;
    if reverse {
        output.append(ctx, last)?;
        output.literal(ctx, between)?;
        append_list(ctx, data, &segments[..len - 1], depth + 1, output)?;
    } else {
        append_list(ctx, data, &segments[..len - 1], depth + 1, output)?;
        output.literal(ctx, between)?;
        output.append(ctx, last)?;
    }
    output.literal(ctx, after)
}

#[cfg(test)]
#[test]
fn digital_duration_preserves_fraction_and_places_sign_once() {
    use crate::api::{EvalOptions, JsEngine};
    let mut engine = JsEngine::new(crate::EngineLimits::default()).unwrap();
    let actual = engine.eval_to_string(r#"
        const f = new Intl.DurationFormat('en', {style:'digital'});
        const p = f.formatToParts({hours:-1, seconds:-10000000, nanoseconds:-1});
        [p.map(x => x.value).join(''), p.filter(x => x.type === 'literal').map(x => x.unit || '-').join(',')].join('|')
    "#, EvalOptions::default()).unwrap();
    assert_eq!(actual, "-1:00:10000000.000000001|-,-");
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
    define_text(ctx, object, "numberingSystem", data.format.system.name())?;
    define_text(
        ctx,
        object,
        "style",
        if data.digital {
            "digital"
        } else {
            data.style.name()
        },
    )?;
    for (i, &(unit, display, _)) in FIELDS.iter().enumerate() {
        define_text(ctx, object, unit, data.units[i].style.name())?;
        define_text(
            ctx,
            object,
            display,
            if data.units[i].always {
                "always"
            } else {
                "auto"
            },
        )?;
    }
    if let Some(digits) = data.fraction_digits {
        let n = ctx.root(Value::int32(i32::from(digits)))?;
        define(ctx, object, "fractionalDigits", n)?;
    }
    Ok(ctx.get(object))
}
