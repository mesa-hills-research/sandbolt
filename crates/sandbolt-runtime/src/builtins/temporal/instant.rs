use super::civil::{format_date, format_time};
use super::duration::{self, Duration};
use super::epoch::{self, MILLISECOND};
use super::iso::{DateTime, EPOCH_LIMIT};
use super::parse::Offset;
use super::*;
use crate::builtins::time_zone::write_offset;

pub(in crate::builtins) static INSTANT: [Native; 14] = [
    Native::constructor("Instant", 1, construct),
    Native::getter("epochMilliseconds", milliseconds),
    Native::getter("epochNanoseconds", nanoseconds),
    Native::method("add", 1, add::<false>),
    Native::method("subtract", 1, add::<true>),
    Native::method("until", 1, difference::<false>),
    Native::method("since", 1, difference::<true>),
    Native::method("round", 1, round_instant),
    Native::method("equals", 1, equals),
    Native::method("toZonedDateTimeISO", 1, to_zoned),
    Native::method("toString", 0, to_string::<true>),
    Native::method("toJSON", 0, to_string::<false>),
    #[cfg(not(feature = "intl-datetime"))]
    Native::method("toLocaleString", 0, to_string::<false>),
    #[cfg(feature = "intl-datetime")]
    Native::method(
        "toLocaleString",
        0,
        locale_string::<{ LocaleKind::Instant as u8 }>,
    ),
    Native::method("valueOf", 0, value_of),
];

pub(in crate::builtins) static INSTANT_STATICS: [Native; 4] = [
    Native::method("from", 1, from),
    Native::method("fromEpochMilliseconds", 1, from_milliseconds),
    Native::method("fromEpochNanoseconds", 1, from_nanoseconds),
    Native::method("compare", 2, compare),
];

pub(super) fn install<'s>(ctx: &mut ExecCtx<'_, 's>, namespace: Handle<'s>) -> JsResult<()> {
    install_class(
        ctx,
        namespace,
        family::INSTANT,
        family::INSTANT_PROTO,
        "Temporal.Instant",
        &INSTANT,
        &INSTANT_STATICS,
    )
}

pub(in crate::builtins) fn make_instant(
    ctx: &mut ExecCtx<'_, '_>,
    target: Option<ObjId>,
    ns: i128,
) -> JsResult<Value> {
    let ns = epoch::check(ctx, ns)?;
    make(
        ctx,
        target,
        family::INSTANT_PROTO,
        InstantData(ns),
        ObjectKind::Instant,
    )
}

fn construct<'s>(ctx: &mut ExecCtx<'_, 's>, _: Handle<'s>, args: Args<'s>) -> JsResult<Value> {
    let target = ctx
        .new_target()
        .ok_or_else(|| ctx.throw_type_error("Instant requires new"))?;
    let item = arg(ctx, args, 0)?;
    let ns = epoch::from_bigint(ctx, item)?;
    make_instant(ctx, Some(target), ns)
}

fn receiver<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>) -> JsResult<i128> {
    match object_data(ctx, this) {
        Some(ObjectData::Instant(data)) => Ok(data.0),
        _ => Err(incompatible(ctx)),
    }
}

fn milliseconds<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>, _: Args<'s>) -> JsResult<Value> {
    Ok(epoch::millis(receiver(ctx, this)?))
}

fn nanoseconds<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>, _: Args<'s>) -> JsResult<Value> {
    let ns = receiver(ctx, this)?;
    epoch::bigint(ctx, ns)
}

fn extract<'s>(ctx: &mut ExecCtx<'_, 's>, item: Handle<'s>) -> JsResult<i128> {
    match object_data(ctx, item) {
        Some(ObjectData::Instant(data)) => return Ok(data.0),
        Some(ObjectData::ZonedDateTime(data)) => return Ok(data.zoned.ns),
        _ => {}
    }
    let item = if ctx.get(item).as_object().is_some() {
        convert::to_string(ctx, item)?
    } else {
        item
    };
    let id = string_id(ctx.get(item))
        .ok_or_else(|| ctx.throw_type_error("Expected an Instant or ISO string"))?;
    let parsed = parse::read(ctx, id, |i| parse::iso(parse::Goal::DateTime, i))?
        .ok_or_else(|| range(ctx))?;
    let date = parsed.date.ok_or_else(|| range(ctx))?;
    let time = parsed.time.ok_or_else(|| range(ctx))?;
    let offset = match parsed.offset.ok_or_else(|| range(ctx))? {
        Offset::Z => 0,
        Offset::Numeric { nanos, .. } => i128::from(nanos),
    };
    epoch::check(ctx, DateTime { date, time }.nanos() - offset)
}

fn from<'s>(ctx: &mut ExecCtx<'_, 's>, _: Handle<'s>, args: Args<'s>) -> JsResult<Value> {
    let item = arg(ctx, args, 0)?;
    let ns = extract(ctx, item)?;
    make_instant(ctx, None, ns)
}

fn from_milliseconds<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    _: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    let item = arg(ctx, args, 0)?;
    let milliseconds = convert::to_number(ctx, item)?;
    if milliseconds.fract() != 0.0 || milliseconds.abs() > (EPOCH_LIMIT / MILLISECOND) as f64 {
        return Err(range(ctx));
    }
    make_instant(ctx, None, milliseconds as i128 * MILLISECOND)
}

fn from_nanoseconds<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    _: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    let item = arg(ctx, args, 0)?;
    let ns = epoch::from_bigint(ctx, item)?;
    make_instant(ctx, None, ns)
}

fn compare<'s>(ctx: &mut ExecCtx<'_, 's>, _: Handle<'s>, args: Args<'s>) -> JsResult<Value> {
    let item = arg(ctx, args, 0)?;
    let a = extract(ctx, item)?;
    let item = arg(ctx, args, 1)?;
    let b = extract(ctx, item)?;
    Ok(order(a.cmp(&b)))
}

fn equals<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>, args: Args<'s>) -> JsResult<Value> {
    let a = receiver(ctx, this)?;
    let item = arg(ctx, args, 0)?;
    Ok(Value::bool(a == extract(ctx, item)?))
}

fn add<'s, const SUBTRACT: bool>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    let ns = receiver(ctx, this)?;
    let item = arg(ctx, args, 0)?;
    let duration = duration::extract(ctx, item)?;
    if duration.0[..4].iter().any(|&n| n != 0) {
        return Err(ctx.throw_range_error("Instant arithmetic requires time units"));
    }
    let delta = duration.time_nanos();
    make_instant(ctx, None, if SUBTRACT { ns - delta } else { ns + delta })
}

fn difference<'s, const SINCE: bool>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    let from = receiver(ctx, this)?;
    let item = arg(ctx, args, 0)?;
    let to = extract(ctx, item)?;
    let opts = options(ctx, args.get(1))?;
    let largest = unit_option(ctx, opts, "largestUnit", true)?;
    let inc = increment(ctx, opts)?;
    let mode = rounding_mode(ctx, opts, Mode::Trunc)?;
    let smallest = unit_option(ctx, opts, "smallestUnit", false)?.unwrap_or(Unit::Nanosecond);
    let largest = largest.unwrap_or(Unit::Second.min(smallest));
    if largest < Unit::Hour || largest > smallest || !smallest.valid_increment(inc, false) {
        return Err(range(ctx));
    }
    let delta = if SINCE { from - to } else { to - from };
    let delta = mode
        .round(delta, smallest.nanos().unwrap() * inc)
        .ok_or_else(|| range(ctx))?;
    duration::make_duration(ctx, None, Duration::from_time(delta, largest))
}

pub(super) fn round_options<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    item: Handle<'s>,
) -> JsResult<(Unit, i128, Mode)> {
    if ctx.get(item) == Value::UNDEFINED {
        return Err(ctx.throw_type_error("Temporal round requires options"));
    }
    let (smallest, inc, mode) = if let Some(id) = string_id(ctx.get(item)) {
        (unit(ctx, id), 1, Mode::HalfExpand)
    } else {
        let opts = options(ctx, Some(item))?;
        let inc = increment(ctx, opts)?;
        let mode = rounding_mode(ctx, opts, Mode::HalfExpand)?;
        (unit_option(ctx, opts, "smallestUnit", false)?, inc, mode)
    };
    Ok((smallest.ok_or_else(|| range(ctx))?, inc, mode))
}

fn round_instant<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    let ns = receiver(ctx, this)?;
    let item = arg(ctx, args, 0)?;
    let (smallest, inc, mode) = round_options(ctx, item)?;
    if smallest < Unit::Hour || inc <= 0 || round::DAY % (smallest.nanos().unwrap() * inc) != 0 {
        return Err(range(ctx));
    }
    let rounded = epoch::round_as_positive(mode, ns, smallest.nanos().unwrap() * inc)
        .ok_or_else(|| range(ctx))?;
    make_instant(ctx, None, rounded)
}

fn to_zoned<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>, args: Args<'s>) -> JsResult<Value> {
    let ns = receiver(ctx, this)?;
    let item = arg(ctx, args, 0)?;
    let zone = zone::from_value(ctx, item)?;
    zoned::make_zoned(ctx, None, ns, zone, Calendar::Iso)
}

fn to_string<'s, const OPTIONS: bool>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    let ns = receiver(ctx, this)?;
    let opts = options(ctx, if OPTIONS { args.get(0) } else { None })?;
    let digits = fractional_digits(ctx, opts)?;
    let mode = rounding_mode(ctx, opts, Mode::Trunc)?;
    let smallest = unit_option(ctx, opts, "smallestUnit", false)?;
    let tz = if let Some(opts) = opts {
        let field = get(ctx, opts, "timeZone")?;
        if ctx.get(field) == Value::UNDEFINED {
            None
        } else {
            Some(zone::from_value(ctx, field)?)
        }
    } else {
        None
    };
    if smallest.is_some_and(|u| u < Unit::Minute) {
        return Err(range(ctx));
    }
    let precision = Precision::from_options(smallest, digits);
    let ns = epoch::round_as_positive(mode, ns, precision.increment()).ok_or_else(|| range(ctx))?;
    let offset = tz.as_ref().map_or(0, |tz| tz.offset(ns));
    let mut text = Text::new();
    format_date_time(&mut text, ns + offset, precision);
    if tz.is_none() {
        text.push(format_args!("Z"));
    } else {
        let offset = Mode::HalfExpand
            .round(offset, round::MINUTE)
            .ok_or_else(|| range(ctx))?;
        write_offset(&mut text, offset).unwrap();
    }
    text.finish(ctx)
}

pub(super) fn format_date_time(text: &mut Text, ns: i128, precision: Precision) {
    let dt = DateTime::from_nanos(ns).unwrap();
    format_date(text, dt.date);
    text.push(format_args!("T"));
    format_time(text, dt.time, precision);
}
