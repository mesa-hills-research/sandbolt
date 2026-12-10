mod civil;
mod duration;
mod epoch;
mod instant;
pub(crate) mod iso;
mod month_day;
mod now;
mod parse;
mod partial_date;
mod round;
#[cfg(test)]
mod tests;
mod year_month;
mod zone;
mod zoned;
pub(crate) use zoned::ZonedDateTimeData;

pub(super) use civil::{DATE, DATE_STATICS, DATE_TIME, DATE_TIME_STATICS, TIME, TIME_STATICS};
pub(super) use duration::{DURATION, DURATION_STATICS};
pub(super) use instant::{INSTANT, INSTANT_STATICS, make_instant};
pub(super) use month_day::{MONTH_DAY, MONTH_DAY_STATICS};
pub(super) use now::NOW;
pub(super) use year_month::{YEAR_MONTH, YEAR_MONTH_STATICS};
pub(super) use zoned::{ZONED, ZONED_STATICS};

use std::fmt::{self, Write};
use std::ops::Range;

use crate::builtins::family::{self, Intrinsic, Native};
use crate::ledger::{AllocResult, TrackedBox};
use crate::object::{ObjectData, ObjectFlags, ObjectKind};
use crate::ops::{convert, property};
use crate::root::{Args, ExecCtx, Handle};
use crate::shape::PropFlags;
use crate::symbol::WellKnown;
use crate::value::{Abrupt, JsResult, ObjId, StrId, Value, ValueKind};

use self::round::{Mode, Unit};

#[derive(Clone, Copy, Debug)]
pub struct PlainDateData(iso::Date);
#[derive(Clone, Copy, Debug)]
pub struct PlainTimeData(iso::Time);
#[derive(Clone, Copy, Debug)]
pub struct PlainDateTimeData(iso::DateTime);
#[derive(Clone, Copy, Debug)]
pub struct DurationData(duration::Duration);

#[cfg(feature = "intl-number")]
pub(in crate::builtins) fn duration_for_intl<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    value: Handle<'s>,
) -> JsResult<[i128; 10]> {
    duration::extract(ctx, value).map(|duration| duration.0)
}
#[derive(Clone, Copy, Debug)]
pub struct PlainYearMonthData(iso::Date);
#[derive(Clone, Copy, Debug)]
pub struct PlainMonthDayData(iso::Date);
#[derive(Clone, Copy, Debug)]
pub struct InstantData(i128);

#[cfg(feature = "intl-datetime")]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::builtins) enum LocaleKind {
    Date,
    Time,
    DateTime,
    YearMonth,
    MonthDay,
    Instant,
    Zoned,
}

#[cfg(feature = "intl-datetime")]
pub(in crate::builtins) struct LocaleInput {
    pub kind: LocaleKind,
    pub nanos: i128,
    pub calendar: Option<sandbolt_intl::calendar::Calendar>,
    pub zone: Option<super::time_zone::TimeZone>,
}

#[cfg(feature = "intl-datetime")]
pub(in crate::builtins) fn locale_input(
    ctx: &ExecCtx<'_, '_>,
    value: Value,
) -> Option<LocaleInput> {
    fn format_calendar(calendar: Calendar) -> sandbolt_intl::calendar::Calendar {
        #[cfg(feature = "intl-calendars")]
        return calendar;
        #[cfg(not(feature = "intl-calendars"))]
        match calendar {
            Calendar::Iso => sandbolt_intl::calendar::Calendar::Iso,
        }
    }

    let date = |date: iso::Date, kind| LocaleInput {
        kind,
        nanos: i128::from(date.days()) * round::DAY,
        calendar: Some(format_calendar(date.calendar)),
        zone: None,
    };
    Some(match &ctx.heap().object(value.as_object()?).data {
        ObjectData::PlainDate(data) => date(data.0, LocaleKind::Date),
        ObjectData::PlainYearMonth(data) => date(data.0, LocaleKind::YearMonth),
        ObjectData::PlainMonthDay(data) => date(data.0, LocaleKind::MonthDay),
        ObjectData::PlainTime(data) => LocaleInput {
            kind: LocaleKind::Time,
            nanos: i128::from(data.0.0),
            calendar: None,
            zone: None,
        },
        ObjectData::PlainDateTime(data) => LocaleInput {
            kind: LocaleKind::DateTime,
            nanos: data.0.nanos(),
            calendar: Some(format_calendar(data.0.date.calendar)),
            zone: None,
        },
        ObjectData::Instant(data) => LocaleInput {
            kind: LocaleKind::Instant,
            nanos: data.0,
            calendar: None,
            zone: None,
        },
        ObjectData::ZonedDateTime(data) => LocaleInput {
            kind: LocaleKind::Zoned,
            nanos: data.zoned.ns,
            calendar: Some(format_calendar(data.zoned.calendar)),
            zone: Some(data.zoned.zone.clone()),
        },
        _ => return None,
    })
}

#[cfg(feature = "intl-datetime")]
fn locale_string<'s, const KIND: u8>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    let input = locale_input(ctx, ctx.get(this))
        .filter(|input| input.kind as u8 == KIND)
        .ok_or_else(|| incompatible(ctx))?;
    super::intl::datetime::temporal_locale_string(ctx, args, input)
}

macro_rules! no_references {
    ($($ty:ty),+) => {$ (
        impl crate::gc::Trace for $ty {
            fn trace(&self, _: &crate::gc::Tracer<'_>) {}
        }
    )+};
}
no_references!(
    PlainDateData,
    PlainTimeData,
    PlainDateTimeData,
    DurationData,
    PlainYearMonthData,
    PlainMonthDayData,
    InstantData
);

pub(super) fn create(ctx: &mut ExecCtx<'_, '_>) -> JsResult<()> {
    let namespace = family::new_namespace(ctx, family::TEMPORAL)?;
    set_tag(ctx, namespace, "Temporal")?;
    civil::install(ctx, namespace)?;
    duration::install(ctx, namespace)?;
    year_month::install(ctx, namespace)?;
    month_day::install(ctx, namespace)?;
    instant::install(ctx, namespace)?;
    zoned::install(ctx, namespace)?;
    now::install(ctx, namespace)
}

fn set_tag<'s>(ctx: &mut ExecCtx<'_, 's>, target: Handle<'s>, name: &str) -> JsResult<()> {
    let heap = ctx.heap();
    let sym = heap.symbol_registry.well_known(WellKnown::ToStringTag);
    let key = heap.symbols.get(sym).unwrap().key();
    let tag = ctx.new_string(name)?;
    super::define_data(ctx, target, key, tag, PropFlags::CONFIGURABLE)
}

fn install_class<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    namespace: Handle<'s>,
    ctor: Intrinsic,
    proto: Intrinsic,
    tag: &str,
    table: &'static [Native],
    statics: &'static [Native],
) -> JsResult<()> {
    let class = &table[0];
    let prototype = family::new_prototype(ctx, proto, Some(ctx.realm().object_proto))?;
    let constructor = family::new_constructor(
        ctx,
        ctor,
        family::native_id(table, 0),
        class.name,
        u32::from(class.length),
        Some(prototype),
    )?;
    family::install_natives(ctx, constructor, statics)?;
    family::install_natives(ctx, prototype, table)?;
    set_tag(ctx, prototype, tag)?;
    let key = ctx.intern_str(class.name)?;
    super::define_data(
        ctx,
        namespace,
        key,
        constructor,
        PropFlags::WRITABLE | PropFlags::CONFIGURABLE,
    )
}

fn make<'s, T: Clone>(
    ctx: &mut ExecCtx<'_, 's>,
    new_target: Option<ObjId>,
    proto: Intrinsic,
    data: T,
    wrap: impl Fn(TrackedBox<T>) -> ObjectKind,
) -> JsResult<Value> {
    let payload = |ledger: &crate::ledger::HeapLedger| -> AllocResult<_> {
        Ok(wrap(TrackedBox::new(ledger, data.clone())?))
    };
    let obj = if let Some(target) = new_target {
        ctx.ordinary_create_from_intrinsic(target, proto, ObjectFlags::EXTENSIBLE, |heap| {
            payload(&heap.ledger)
        })?
    } else {
        let proto = ctx.intrinsic(proto)?;
        ctx.make_object(Some(proto), ObjectFlags::EXTENSIBLE, payload)?
    };
    Ok(ctx.get(obj))
}

fn object_data<'s, 'a>(ctx: &'a ExecCtx<'_, 's>, value: Handle<'s>) -> Option<&'a ObjectData> {
    Some(&ctx.heap().object(ctx.get(value).as_object()?).data)
}

fn arg<'s>(ctx: &mut ExecCtx<'_, 's>, args: Args<'s>, i: usize) -> JsResult<Handle<'s>> {
    match args.get(i) {
        Some(handle) => Ok(handle),
        None => ctx.root(Value::UNDEFINED),
    }
}

fn get<'s>(ctx: &mut ExecCtx<'_, 's>, obj: Handle<'s>, key: &str) -> JsResult<Handle<'s>> {
    let key = ctx.intern_str(key)?;
    let value = property::get_property(ctx, obj, key)?;
    ctx.root(value)
}

fn integer_truncation<'s>(ctx: &mut ExecCtx<'_, 's>, value: Handle<'s>) -> JsResult<f64> {
    let n = convert::to_number(ctx, value)?;
    if !n.is_finite() {
        return Err(ctx.throw_range_error("Expected a finite number"));
    }
    Ok(n.trunc())
}

fn integer<'s>(ctx: &mut ExecCtx<'_, 's>, value: Handle<'s>) -> JsResult<i64> {
    Ok(integer_truncation(ctx, value)? as i64)
}

fn integer_arg<'s>(ctx: &mut ExecCtx<'_, 's>, args: Args<'s>, index: usize) -> JsResult<i64> {
    let value = arg(ctx, args, index)?;
    integer(ctx, value)
}

fn string_id(value: Value) -> Option<StrId> {
    match value.decode() {
        ValueKind::String(id) => Some(id),
        _ => None,
    }
}

fn string_is(ctx: &ExecCtx<'_, '_>, id: StrId, text: &str) -> bool {
    ctx.heap().string(id).len() as usize == text.len()
        && ctx.heap().string_units(id).eq(text.bytes().map(u16::from))
}

fn string_option<'s, T: Copy>(
    ctx: &mut ExecCtx<'_, 's>,
    options: Option<Handle<'s>>,
    name: &str,
    valid: &[(&str, T)],
) -> JsResult<Option<T>> {
    let Some(id) = option_string(ctx, options, name)? else {
        return Ok(None);
    };
    valid
        .iter()
        .find_map(|&(key, value)| string_is(ctx, id, key).then_some(value))
        .map(Some)
        .ok_or_else(|| ctx.throw_range_error("Invalid Temporal option"))
}

fn options<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    value: Option<Handle<'s>>,
) -> JsResult<Option<Handle<'s>>> {
    let Some(value) = value.filter(|&value| ctx.get(value) != Value::UNDEFINED) else {
        return Ok(None);
    };
    if ctx.get(value).as_object().is_some() {
        Ok(Some(value))
    } else {
        Err(ctx.throw_type_error("Temporal options must be an object"))
    }
}

fn overflow<'s>(ctx: &mut ExecCtx<'_, 's>, value: Option<Handle<'s>>) -> JsResult<bool> {
    let options = options(ctx, value)?;
    Ok(string_option(
        ctx,
        options,
        "overflow",
        &[("constrain", true), ("reject", false)],
    )?
    .unwrap_or(true))
}

#[cfg(feature = "intl-calendars")]
use sandbolt_intl::calendar::Calendar;

#[cfg(not(feature = "intl-calendars"))]
#[derive(Clone, Copy, Debug, Default, Eq, Ord, PartialEq, PartialOrd)]
enum Calendar {
    #[default]
    Iso,
}

#[cfg(not(feature = "intl-calendars"))]
impl Calendar {
    const fn id(self) -> &'static str {
        "iso8601"
    }

    fn parse(text: &str) -> Option<Self> {
        text.eq_ignore_ascii_case("iso8601").then_some(Self::Iso)
    }

    const fn has_eras(self) -> bool {
        false
    }
}

fn calendar_span(ctx: &ExecCtx<'_, '_>, id: StrId, span: Range<usize>) -> Option<Calendar> {
    let mut bytes = [0; 32];
    let out = bytes.get_mut(..span.len())?;
    for (dst, src) in out
        .iter_mut()
        .zip(ctx.heap().string_units(id).skip(span.start))
    {
        *dst = u8::try_from(src).ok()?;
    }
    Calendar::parse(std::str::from_utf8(out).ok()?)
}

fn annotation_calendar(
    ctx: &mut ExecCtx<'_, '_>,
    id: StrId,
    span: Option<Range<usize>>,
) -> JsResult<Calendar> {
    span.map_or(Ok(Calendar::Iso), |span| {
        calendar_span(ctx, id, span)
            .ok_or_else(|| ctx.throw_range_error("Unsupported Temporal calendar"))
    })
}

fn slot_calendar<'s>(ctx: &ExecCtx<'_, 's>, value: Handle<'s>) -> Option<Calendar> {
    Some(match object_data(ctx, value)? {
        ObjectData::PlainDate(value) => value.0.calendar,
        ObjectData::PlainDateTime(value) => value.0.date.calendar,
        ObjectData::PlainYearMonth(value) => value.0.calendar,
        ObjectData::PlainMonthDay(value) => value.0.calendar,
        ObjectData::ZonedDateTime(value) => value.zoned.calendar,
        _ => return None,
    })
}

fn calendar_from_fields<'s>(ctx: &mut ExecCtx<'_, 's>, item: Handle<'s>) -> JsResult<Calendar> {
    if let Some(cal) = slot_calendar(ctx, item) {
        return Ok(cal);
    }
    let cal = get(ctx, item, "calendar")?;
    if ctx.get(cal) == Value::UNDEFINED {
        Ok(Calendar::Iso)
    } else {
        calendar(ctx, cal, true)
    }
}

fn calendar<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    value: Handle<'s>,
    allow_string: bool,
) -> JsResult<Calendar> {
    let Some(id) = string_id(ctx.get(value)) else {
        if allow_string && let Some(cal) = slot_calendar(ctx, value) {
            return Ok(cal);
        }
        return Err(ctx.throw_type_error("Expected a Temporal calendar identifier"));
    };
    if let Some(cal) = calendar_span(ctx, id, 0..ctx.heap().string(id).len() as usize) {
        return Ok(cal);
    }
    if allow_string
        && let Some(parsed) =
            parse::read(ctx, id, |input| parse::iso(parse::Goal::Calendar, input))?
    {
        return annotation_calendar(ctx, id, parsed.calendar);
    }
    Err(ctx.throw_range_error("Unsupported Temporal calendar"))
}

#[derive(Clone, Copy, Default)]
enum CalendarName {
    #[default]
    Auto,
    Never,
    Always,
    Critical,
}

impl CalendarName {
    fn read<'s>(ctx: &mut ExecCtx<'_, 's>, opts: Option<Handle<'s>>) -> JsResult<Self> {
        Ok(string_option(
            ctx,
            opts,
            "calendarName",
            &[
                ("auto", Self::Auto),
                ("never", Self::Never),
                ("always", Self::Always),
                ("critical", Self::Critical),
            ],
        )?
        .unwrap_or_default())
    }

    fn show(self, cal: Calendar) -> bool {
        match self {
            Self::Always | Self::Critical => true,
            Self::Auto => cal != Calendar::Iso,
            Self::Never => false,
        }
    }

    fn write(self, text: &mut Text, cal: Calendar) {
        if self.show(cal) {
            let mark = if matches!(self, Self::Critical) {
                "!"
            } else {
                ""
            };
            text.push(format_args!("[{mark}u-ca={}]", cal.id()));
        }
    }
}

fn incompatible(ctx: &mut ExecCtx<'_, '_>) -> Abrupt {
    ctx.throw_type_error("Incompatible Temporal receiver")
}

fn range(ctx: &mut ExecCtx<'_, '_>) -> Abrupt {
    ctx.throw_range_error("Temporal value is outside the valid range")
}

fn value_of<'s>(ctx: &mut ExecCtx<'_, 's>, _: Handle<'s>, _: Args<'s>) -> JsResult<Value> {
    Err(ctx.throw_type_error("Use a Temporal comparison method instead"))
}

fn order(value: std::cmp::Ordering) -> Value {
    Value::int32(value as i32)
}

fn unit(ctx: &ExecCtx<'_, '_>, id: StrId) -> Option<Unit> {
    Unit::NAMES
        .into_iter()
        .zip(Unit::PLURALS)
        .zip(Unit::ALL)
        .find_map(|((name, plural), unit)| {
            (string_is(ctx, id, name) || string_is(ctx, id, plural)).then_some(unit)
        })
}

fn option_string<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    options: Option<Handle<'s>>,
    name: &str,
) -> JsResult<Option<StrId>> {
    let Some(options) = options else {
        return Ok(None);
    };
    let field = get(ctx, options, name)?;
    if ctx.get(field) == Value::UNDEFINED {
        return Ok(None);
    }
    let s = convert::to_string(ctx, field)?;
    Ok(string_id(ctx.get(s)))
}

fn unit_option<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    options: Option<Handle<'s>>,
    name: &str,
    auto: bool,
) -> JsResult<Option<Unit>> {
    let id = option_string(ctx, options, name)?;
    read_unit(ctx, id, auto)
}

fn read_unit(ctx: &mut ExecCtx<'_, '_>, id: Option<StrId>, auto: bool) -> JsResult<Option<Unit>> {
    let Some(id) = id else { return Ok(None) };
    if auto && string_is(ctx, id, "auto") {
        return Ok(None);
    }
    unit(ctx, id)
        .map(Some)
        .ok_or_else(|| ctx.throw_range_error("Invalid Temporal unit"))
}

fn rounding_mode<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    options: Option<Handle<'s>>,
    default: Mode,
) -> JsResult<Mode> {
    Ok(string_option(ctx, options, "roundingMode", &Mode::OPTIONS)?.unwrap_or(default))
}

fn increment<'s>(ctx: &mut ExecCtx<'_, 's>, options: Option<Handle<'s>>) -> JsResult<i128> {
    let Some(options) = options else {
        return Ok(1);
    };
    let field = get(ctx, options, "roundingIncrement")?;
    if ctx.get(field) == Value::UNDEFINED {
        return Ok(1);
    }
    let increment = integer(ctx, field)?;
    if !(1..=1_000_000_000).contains(&increment) {
        return Err(range(ctx));
    }
    Ok(i128::from(increment))
}

fn fractional_digits<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    obj: Option<Handle<'s>>,
) -> JsResult<Option<usize>> {
    let Some(obj) = obj else {
        return Ok(None);
    };
    let field = get(ctx, obj, "fractionalSecondDigits")?;
    let raw = ctx.get(field);
    if raw == Value::UNDEFINED {
        return Ok(None);
    }
    if let Some(n) = raw.as_number() {
        let n = n.floor();
        return if (0.0..=9.0).contains(&n) {
            Ok(Some(n as usize))
        } else {
            Err(range(ctx))
        };
    }
    let s = convert::to_string(ctx, field)?;
    if string_is(ctx, string_id(ctx.get(s)).unwrap(), "auto") {
        Ok(None)
    } else {
        Err(range(ctx))
    }
}

#[derive(Clone, Copy)]
enum Precision {
    Auto,
    Minute,
    Digits(usize),
}

impl Precision {
    fn from_options(unit: Option<Unit>, digits: Option<usize>) -> Self {
        match unit {
            Some(Unit::Minute) => Self::Minute,
            Some(Unit::Second) => Self::Digits(0),
            Some(Unit::Millisecond) => Self::Digits(3),
            Some(Unit::Microsecond) => Self::Digits(6),
            Some(Unit::Nanosecond) => Self::Digits(9),
            _ => digits.map_or(Self::Auto, Self::Digits),
        }
    }

    fn increment(self) -> i128 {
        match self {
            Self::Auto => 1,
            Self::Minute => round::MINUTE,
            Self::Digits(digits) => 10_i128.pow(9 - digits as u32),
        }
    }
}

struct Text {
    bytes: [u8; 224],
    len: usize,
}

impl Text {
    fn new() -> Self {
        Self {
            bytes: [0; 224],
            len: 0,
        }
    }

    fn push(&mut self, args: fmt::Arguments<'_>) {
        self.write_fmt(args).unwrap();
    }

    fn finish(self, ctx: &mut ExecCtx<'_, '_>) -> JsResult<Value> {
        let s = ctx.new_latin1(&self.bytes[..self.len])?;
        Ok(ctx.get(s))
    }

    fn fraction(&mut self, nanos: i128, precision: Precision) {
        let digits = match precision {
            Precision::Auto => {
                if nanos == 0 {
                    return;
                }
                let mut trailing = nanos;
                let mut digits = 9;
                while trailing % 10 == 0 {
                    trailing /= 10;
                    digits -= 1;
                }
                digits
            }
            Precision::Digits(digits) => digits,
            Precision::Minute => return,
        };
        if digits > 0 {
            let n = nanos / 10_i128.pow(9 - digits as u32);
            self.push(format_args!(".{n:0digits$}"));
        }
    }
}

impl Write for Text {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let end = self.len + s.len();
        self.bytes
            .get_mut(self.len..end)
            .ok_or(fmt::Error)?
            .copy_from_slice(s.as_bytes());
        self.len = end;
        Ok(())
    }
}
