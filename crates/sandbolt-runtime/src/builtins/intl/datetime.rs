use sandbolt_intl::calendar::Calendar;
use sandbolt_intl::datetime::{
    Components, DateFields, DateLocale, Field, Format, FormatOptions, HourCycle, Source, Style,
    Width, ZoneFields,
};
use sandbolt_intl::number::{NumberLocale, NumberingSystem};

use crate::builtins::{core, make_native_fn, num_date::date, set_fn_metadata, time_zone};
use crate::gc::{Trace, Tracer};
use crate::ops::property::PropertyDescriptor;

use super::*;

#[derive(Clone, Debug)]
pub struct DateTimeFormatData {
    state: State,
    bound: Option<ObjId>,
}

impl Trace for DateTimeFormatData {
    fn trace(&self, tracer: &Tracer<'_>) {
        self.state.tag.trace(tracer);
        self.bound.trace(tracer);
    }
}

#[derive(Clone, Debug)]
struct State {
    format: Format,
    tag: StrId,
    zone: time_zone::TimeZone,
    explicit_zone: bool,
    date_style: Option<Style>,
    time_style: Option<Style>,
}

impl State {
    fn zone_id(&self) -> time_zone::ZoneId {
        if self.explicit_zone {
            self.zone.id()
        } else {
            self.zone.primary_id()
        }
    }
}

pub(in crate::builtins) static DATE_TIME_FORMAT: [Native; 6] = [
    Native::constructor("DateTimeFormat", 0, construct),
    Native::getter("format", format_getter),
    Native::method("formatToParts", 1, format_to_parts),
    Native::method("formatRange", 2, format_range::<false>),
    Native::method("formatRangeToParts", 2, format_range::<true>),
    Native::method("resolvedOptions", 0, resolved_options),
];

pub(in crate::builtins) static DATE_TIME_STATICS: [Native; 1] =
    [Native::method("supportedLocalesOf", 1, supported_locales)];

pub(in crate::builtins) static DATE_TIME_INTERNAL: [Native; 1] =
    [Native::method("", 1, format_bound)];

fn construct<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>, args: Args<'s>) -> JsResult<Value> {
    let target = ctx.new_target();
    let object = new_object(ctx, target, family::DATE_TIME_FORMAT_PROTO)?;
    let state = create(ctx, args, Required::Any, Defaults::Date)?;
    let id = ctx.object_id(object)?;
    ctx.allocate(|rt| {
        let data = TrackedBox::new(
            &rt.heap.ledger,
            DateTimeFormatData {
                state: state.clone(),
                bound: None,
            },
        )?;
        rt.heap.objects.write(id).unwrap().data = ObjectData::DateTimeFormat(data);
        Ok(())
    })?;
    if target.is_none() && legacy_instance(ctx, this)? {
        let key = legacy_symbol(ctx)?;
        let descriptor = PropertyDescriptor {
            value: Some(object),
            writable: Some(false),
            enumerable: Some(false),
            configurable: Some(false),
            ..PropertyDescriptor::default()
        };
        if !property::define_own_property(ctx, this, key, descriptor)? {
            return Err(ctx.throw_type_error("Cannot initialize legacy Intl.DateTimeFormat"));
        }
        return Ok(ctx.get(this));
    }
    Ok(ctx.get(object))
}

fn legacy_instance<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>) -> JsResult<bool> {
    let ctor = ctx.intrinsic(family::DATE_TIME_FORMAT_CTOR)?;
    let ctor = ctx.root(Value::object(ctor))?;
    Ok(core::ordinary_has_instance(ctx, ctor, this)? == Value::bool(true))
}

fn supported_locales<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    _: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    let names = locale_list(ctx, args.get(0))?;
    let opts = options(ctx, args.get(1), true)?;
    matcher(ctx, opts)?;
    let result = ctx.new_array()?;
    let output = ctx.get(result);
    let mut index = 0;
    for name in names.iter() {
        if match_name(ctx, name, DateLocale::lookup)?.is_some() {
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

#[derive(Clone, Copy)]
enum Required {
    Any,
    Date,
    Time,
}
#[derive(Clone, Copy)]
enum Defaults {
    All,
    Date,
    Time,
}

fn type_option<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    opts: Option<Handle<'s>>,
    temp: &mut Locale,
    name: &str,
    key: &'static str,
) -> JsResult<Option<Charge>> {
    let Some(value) = option_text(ctx, opts, name)? else {
        return Ok(None);
    };
    let charge = scratch(ctx, value.len())?;
    temp.set_keyword(key, &value)
        .map_err(|_| ctx.throw_range_error("Invalid Intl Unicode extension type"))?;
    Ok(Some(charge))
}

fn negotiate<T: Copy + Eq>(
    tag: &mut Locale,
    requested: &Locale,
    key: &'static str,
    override_value: Option<T>,
    default: T,
    lookup: impl Fn(&str) -> Option<T>,
) -> T {
    let value = requested.keyword(key);
    let extension = value.and_then(lookup);
    let resolved = override_value.or(extension).unwrap_or(default);
    if extension == Some(resolved) {
        tag.set_keyword(key, value.unwrap()).unwrap();
    }
    resolved
}

fn create<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    args: Args<'s>,
    required: Required,
    defaults: Defaults,
) -> JsResult<State> {
    let names = locale_list(ctx, args.get(0))?;
    let opts = options(ctx, args.get(1), true)?;
    matcher(ctx, opts)?;
    let _charge = scratch(ctx, 128)?;
    let mut option_locale = Locale::parse("und").unwrap();
    let _calendar_charge = type_option(ctx, opts, &mut option_locale, "calendar", "ca")?;
    let _numbering_charge = type_option(ctx, opts, &mut option_locale, "numberingSystem", "nu")?;
    let hour12 =
        option(ctx, opts, "hour12")?.map(|x| convert::to_boolean_value(ctx.heap(), ctx.get(x)));
    let hour_cycle = enum_option(
        ctx,
        opts,
        "hourCycle",
        &HourCycle::OPTIONS.map(|(s, value)| (s, Some(value))),
        None,
    )?;
    let mut requested = None;
    let mut requested_charge = None;
    let mut matched = None;
    for name in names.iter() {
        ctx.tick_interrupt(name.len().min(u32::MAX as usize) as u32)?;
        let charge = scratch(ctx, name.len())?;
        let locale = Locale::parse(name).expect("canonical locale identifier");
        if let Some(found) = DateLocale::lookup(&locale) {
            matched = Some(found);
            requested = Some(locale);
            requested_charge = Some(charge);
            break;
        }
    }
    let _requested_charge = requested_charge;
    if matched.is_none() {
        // Host extensions do not participate in resolving the requested locale list.
        matched = if let Some(host) = &ctx.runtime.locale {
            DateLocale::lookup(&host.0)
        } else {
            platform_locale().as_ref().and_then(DateLocale::lookup)
        };
    }
    let locale = matched.unwrap_or_else(DateLocale::fallback);
    let mut tag = Locale::parse(locale.name()).expect("CLDR date locale");
    let requested = requested.unwrap_or_else(|| tag.clone());
    let number_locale = NumberLocale::lookup(&tag).unwrap_or_else(NumberLocale::fallback);
    let default_digits = number_locale.numbering_system();
    let default_calendar = tag
        .calendars()
        .find_map(Calendar::parse)
        .unwrap_or(Calendar::Gregorian);
    let mut allowed = [None; 4];
    for (slot, name) in allowed.iter_mut().zip(tag.hour_cycles()) {
        *slot = HourCycle::parse(name);
    }
    let default_cycle = allowed[0].unwrap_or(HourCycle::H23);
    let digits = negotiate(
        &mut tag,
        &requested,
        "nu",
        option_locale
            .keyword("nu")
            .and_then(NumberingSystem::lookup),
        default_digits,
        NumberingSystem::lookup,
    );
    let calendar = negotiate(
        &mut tag,
        &requested,
        "ca",
        option_locale.keyword("ca").and_then(Calendar::parse),
        default_calendar,
        Calendar::parse,
    );
    let cycle = if let Some(hour12) = hour12 {
        allowed
            .into_iter()
            .flatten()
            .find(|cycle| cycle.twelve() == hour12)
            .unwrap_or(if hour12 {
                HourCycle::H12
            } else {
                HourCycle::H23
            })
    } else {
        negotiate(
            &mut tag,
            &requested,
            "hc",
            hour_cycle,
            default_cycle,
            HourCycle::parse,
        )
    };
    let (zone, explicit_zone) = if let Some(zone) = option_text(ctx, opts, "timeZone")? {
        (
            time_zone::load_name(ctx, &zone).map_err(|error| time_zone::zone_error(ctx, error))?,
            true,
        )
    } else {
        (time_zone::default_zone(ctx)?, false)
    };
    let mut request = Components::default();
    for field in Field::ALL {
        if field == Field::Fraction {
            if let Some(value) = option(ctx, opts, field.name())? {
                let number = convert::to_number(ctx, value)?;
                if !(1.0..=3.0).contains(&number) {
                    return Err(
                        ctx.throw_range_error("fractionalSecondDigits must be between 1 and 3")
                    );
                }
                request.fraction = number.floor() as u8;
                request.set(field, Width::Numeric);
            }
            continue;
        }
        const NUMERIC: [(&str, Width); 2] =
            [("numeric", Width::Numeric), ("2-digit", Width::TwoDigit)];
        const TEXT: [(&str, Width); 3] = [
            ("narrow", Width::Narrow),
            ("short", Width::Short),
            ("long", Width::Long),
        ];
        const MONTH: [(&str, Width); 5] = [NUMERIC[0], NUMERIC[1], TEXT[0], TEXT[1], TEXT[2]];
        const ZONE: [(&str, Width); 6] = [
            TEXT[1],
            TEXT[2],
            ("shortOffset", Width::ShortOffset),
            ("longOffset", Width::LongOffset),
            ("shortGeneric", Width::ShortGeneric),
            ("longGeneric", Width::LongGeneric),
        ];
        let valid: &[(_, _)] = match field {
            Field::Weekday | Field::Era | Field::DayPeriod => &TEXT,
            Field::Month => &MONTH,
            Field::Zone => &ZONE,
            _ => &NUMERIC,
        };
        if let Some(value) = option(ctx, opts, field.name())? {
            let value = convert::to_string(ctx, value)?;
            let ValueKind::String(id) = ctx.get(value).decode() else {
                unreachable!()
            };
            let width = valid
                .iter()
                .find_map(|&(name, width)| {
                    ctx.heap()
                        .string_units(id)
                        .eq(name.bytes().map(u16::from))
                        .then_some(width)
                })
                .ok_or_else(|| ctx.throw_range_error("Invalid Intl date component width"))?;
            request.set(field, width);
        }
    }
    let basic = enum_option(
        ctx,
        opts,
        "formatMatcher",
        &[("basic", true), ("best fit", false)],
        false,
    )?;
    let styles = Style::OPTIONS.map(|(s, value)| (s, Some(value)));
    let date_style = enum_option(ctx, opts, "dateStyle", &styles, None)?;
    let time_style = enum_option(ctx, opts, "timeStyle", &styles, None)?;
    if date_style.is_some() || time_style.is_some() {
        if request.has(&Field::ALL)
            || date_style.is_some() && matches!(required, Required::Time)
            || time_style.is_some() && matches!(required, Required::Date)
        {
            return Err(ctx.throw_type_error("Intl date styles conflict with component options"));
        }
    } else {
        let date = !matches!(required, Required::Time)
            && request.has(&[Field::Weekday, Field::Year, Field::Month, Field::Day]);
        let time = !matches!(required, Required::Date)
            && request.has(&[
                Field::DayPeriod,
                Field::Hour,
                Field::Minute,
                Field::Second,
                Field::Fraction,
            ]);
        if !date && !time {
            if !matches!(defaults, Defaults::Time) {
                for field in [Field::Year, Field::Month, Field::Day] {
                    request.set(field, Width::Numeric);
                }
            }
            if !matches!(defaults, Defaults::Date) {
                for field in [Field::Hour, Field::Minute, Field::Second] {
                    request.set(field, Width::Numeric);
                }
            }
        }
    }
    let format = Format::new(
        FormatOptions {
            locale,
            calendar,
            digits,
            decimal: number_locale.decimal_separator(digits),
            cycle,
            request,
            date_style,
            time_style,
            basic,
        },
        || ctx.tick_interrupt(1),
    )?;
    let tag = ctx.new_string(&tag.to_string())?;
    let ValueKind::String(tag) = ctx.get(tag).decode() else {
        unreachable!()
    };
    Ok(State {
        format,
        tag,
        zone,
        explicit_zone,
        date_style,
        time_style,
    })
}

fn data(ctx: &ExecCtx<'_, '_>, value: Value) -> Option<DateTimeFormatData> {
    let id = value.as_object()?;
    let ObjectData::DateTimeFormat(data) = &ctx.heap().object(id).data else {
        return None;
    };
    Some((**data).clone())
}

fn unwrap_legacy<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
) -> JsResult<(Handle<'s>, DateTimeFormatData)> {
    if let Some(data) = data(ctx, ctx.get(this)) {
        return Ok((this, data));
    }
    if legacy_instance(ctx, this)? {
        let key = legacy_symbol(ctx)?;
        let fallback = property::get_property(ctx, this, key)?;
        if let Some(data) = data(ctx, fallback) {
            return Ok((ctx.root(fallback)?, data));
        }
    }
    Err(ctx.throw_type_error("Incompatible Intl.DateTimeFormat receiver"))
}

fn state(ctx: &mut ExecCtx<'_, '_>, value: Value) -> JsResult<State> {
    data(ctx, value)
        .map(|data| data.state)
        .ok_or_else(|| ctx.throw_type_error("Incompatible Intl.DateTimeFormat receiver"))
}

fn format_getter<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>, _: Args<'s>) -> JsResult<Value> {
    let (receiver, data) = unwrap_legacy(ctx, this)?;
    if let Some(bound) = data.bound {
        return Ok(Value::object(bound));
    }
    let target = make_native_fn(ctx, family::native_id(&DATE_TIME_INTERNAL, 0), "", 1, false)?;
    let bound = ctx.bind_function(target, receiver, Args::empty())?;
    set_fn_metadata(ctx, bound, "", 1)?;
    let id = ctx.object_id(receiver)?;
    let bound = ctx.object_id(bound)?;
    let ObjectData::DateTimeFormat(data) = &mut ctx.runtime.heap.objects.write(id).unwrap().data
    else {
        unreachable!()
    };
    data.bound = Some(bound);
    Ok(Value::object(bound))
}

fn resolved_options<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    _: Args<'s>,
) -> JsResult<Value> {
    let (_, data) = unwrap_legacy(ctx, this)?;
    let state = data.state;
    let result = ctx.new_object()?;
    let locale = ctx.root(Value::string(state.tag))?;
    define(ctx, result, "locale", locale)?;
    for (key, text) in [
        ("calendar", state.format.calendar.id()),
        ("numberingSystem", state.format.digits.name()),
        ("timeZone", state.zone_id().as_str()),
    ] {
        let value = ctx.new_string(text)?;
        define(ctx, result, key, value)?;
    }
    let resolved = state.format.resolved();
    if resolved.get(Field::Hour).is_some() {
        let hour_cycle = state.format.cycle;
        let text = ctx.new_string(hour_cycle.name())?;
        define(ctx, result, "hourCycle", text)?;
        let hour12 = ctx.root(Value::bool(hour_cycle.twelve()))?;
        define(ctx, result, "hour12", hour12)?;
    }
    if state.date_style.is_some() || state.time_style.is_some() {
        for (key, value) in [
            ("dateStyle", state.date_style),
            ("timeStyle", state.time_style),
        ] {
            if let Some(style) = value {
                let value = ctx.new_string(style.name())?;
                define(ctx, result, key, value)?;
            }
        }
    } else {
        for field in Field::ALL {
            if let Some(width) = resolved.get(field) {
                let value = if field == Field::Fraction {
                    ctx.root(Value::int32(i32::from(resolved.fraction)))?
                } else {
                    ctx.new_string(width.name())?
                };
                define(ctx, result, field.name(), value)?;
            }
        }
    }
    Ok(ctx.get(result))
}

fn timestamp<'s>(ctx: &mut ExecCtx<'_, 's>, arg: Option<Handle<'s>>) -> JsResult<f64> {
    if let Some(arg) = arg.filter(|&arg| ctx.get(arg) != Value::UNDEFINED) {
        convert::to_number(ctx, arg)
    } else {
        Ok(date::now())
    }
}

fn clipped(ctx: &mut ExecCtx<'_, '_>, number: f64) -> JsResult<i64> {
    let number = date::clip(number);
    if number.is_nan() {
        Err(ctx.throw_range_error("Invalid date value"))
    } else {
        Ok(number as i64)
    }
}

fn format_bound<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    let state = state(ctx, ctx.get(this))?;
    let number = timestamp(ctx, args.get(0))?;
    let time = clipped(ctx, number)?;
    output::<false>(ctx, state, time, None)
}

fn format_to_parts<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    let state = state(ctx, ctx.get(this))?;
    let number = timestamp(ctx, args.get(0))?;
    let time = clipped(ctx, number)?;
    output::<true>(ctx, state, time, None)
}

fn format_range<'s, const PARTS: bool>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    let state = state(ctx, ctx.get(this))?;
    let (Some(start), Some(end)) = (args.get(0), args.get(1)) else {
        return Err(ctx.throw_type_error("Date range requires two endpoints"));
    };
    if ctx.get(start) == Value::UNDEFINED || ctx.get(end) == Value::UNDEFINED {
        return Err(ctx.throw_type_error("Date range requires two endpoints"));
    }
    let start = convert::to_number(ctx, start)?;
    let end = convert::to_number(ctx, end)?;
    let start = clipped(ctx, start)?;
    let end = clipped(ctx, end)?;
    output::<PARTS>(ctx, state, start, Some(end))
}

pub(in crate::builtins) fn locale_string<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    args: Args<'s>,
    timestamp: i64,
    date: bool,
    time: bool,
) -> JsResult<Value> {
    let (required, defaults) = match (date, time) {
        (true, true) => (Required::Any, Defaults::All),
        (true, false) => (Required::Date, Defaults::Date),
        _ => (Required::Time, Defaults::Time),
    };
    let state = create(ctx, args, required, defaults)?;
    output::<false>(ctx, state, timestamp, None)
}

fn fields<'a>(
    calendar: Calendar,
    zone: &'a time_zone::TimeZone,
    zone_id: &'a str,
    timestamp: i64,
) -> DateFields<'a> {
    let epoch_seconds = timestamp.div_euclid(1000);
    let offset = zone.offset_seconds(epoch_seconds);
    let zone = ZoneFields {
        id: if matches!(zone, time_zone::TimeZone::Fixed(_)) {
            ""
        } else {
            zone_id
        },
        utc: matches!(zone, time_zone::TimeZone::Utc(_)),
        offset,
        daylight: zone.is_daylight(epoch_seconds),
        epoch_seconds,
    };
    local_fields(calendar, timestamp + i64::from(offset) * 1000, zone)
}

fn local_fields(calendar: Calendar, timestamp: i64, zone: ZoneFields<'_>) -> DateFields<'_> {
    const DAY: i64 = 86_400_000;
    let day = timestamp.div_euclid(DAY);
    let time = timestamp.rem_euclid(DAY) as u32;
    let date = calendar.fields(day);
    DateFields {
        era: date.era,
        year: i64::from(date.era_year.unwrap_or(date.year)),
        month: u32::from(date.month_code.number),
        month_leap: date.month_code.leap,
        in_leap_year: date.in_leap_year,
        day: u32::from(date.day),
        weekday: (day + 4).rem_euclid(7) as u32,
        hour: time / 3_600_000,
        minute: time / 60_000 % 60,
        second: time / 1_000 % 60,
        millis: time % 1_000,
        zone,
    }
}

fn output<const PARTS: bool>(
    ctx: &mut ExecCtx<'_, '_>,
    state: State,
    start: i64,
    end: Option<i64>,
) -> JsResult<Value> {
    let id = state.zone_id();
    let start = fields(state.format.calendar, &state.zone, id.as_str(), start);
    let range = end.map(|end| fields(state.format.calendar, &state.zone, id.as_str(), end));
    let result = if PARTS {
        let array = ctx.new_array()?;
        Some(ctx.get(array))
    } else {
        None
    };
    let mut text = TrackedVec::<u16>::new();
    let mut i = 0;
    let mut emit = |kind, value: &str, source: Source| {
        ctx.tick_interrupt(1)?;
        if let Some(array) = result {
            ctx.with_scope(|ctx| {
                let array = ctx.root(array)?;
                let part = ctx.new_object()?;
                let kind = ctx.new_string(kind)?;
                define(ctx, part, "type", kind)?;
                let value = ctx.new_string(value)?;
                define(ctx, part, "value", value)?;
                if range.is_some() {
                    let source = ctx.new_string(source.name())?;
                    define(ctx, part, "source", source)?;
                }
                array_push(ctx, array, i, part)
            })?;
            i += 1;
        } else {
            let count = value.encode_utf16().count();
            ctx.allocate(|rt| text.try_reserve(&rt.heap.ledger, count))?;
            for unit in value.encode_utf16() {
                text.push_reserved(unit);
            }
        }
        Ok(())
    };
    if let Some(end) = range {
        state.format.range(start, end, &mut emit)?;
    } else {
        state.format.parts(start, &mut emit)?;
    }
    if let Some(array) = result {
        Ok(array)
    } else {
        let string = ctx.new_utf16(&text)?;
        Ok(ctx.get(string))
    }
}
