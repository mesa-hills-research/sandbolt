use crate::atom::PropKey;
use crate::builtins::time_zone::{Disambiguation, TimeZone, write_offset};
use crate::gc::{Trace, Tracer};

use super::civil::{self, Fields};
use super::duration::{self, Duration, Relative};
use super::instant::{format_date_time, make_instant};
use super::iso::{Date, DateTime, EPOCH_LIMIT, Time};
use super::parse::Offset;
use super::round::{DAY, HOUR, MINUTE};
use super::*;

#[derive(Clone, Debug)]
pub struct ZonedDateTimeData {
    pub(super) zoned: Zoned,
    name: PropKey,
}

impl Trace for ZonedDateTimeData {
    fn trace(&self, tracer: &Tracer<'_>) {
        self.name.trace(tracer);
    }
}

#[derive(Clone, Debug)]
pub(super) struct Zoned {
    pub ns: i128,
    pub zone: TimeZone,
    pub calendar: Calendar,
}

impl Zoned {
    pub(super) fn local(&self) -> DateTime {
        self.local_at(self.ns)
    }

    fn local_at(&self, ns: i128) -> DateTime {
        let mut local = DateTime::from_nanos(ns + self.zone.offset(ns)).unwrap();
        local.date = local.date.with_calendar(self.calendar);
        local
    }

    pub(super) fn add(
        &self,
        ctx: &mut ExecCtx<'_, '_>,
        duration: Duration,
        constrain: bool,
    ) -> JsResult<i128> {
        let [years, months, weeks, days, ..] = duration.0;
        let ns = if [years, months, weeks, days] == [0; 4] {
            self.ns
        } else {
            let local = self.local();
            let date = local
                .date
                .add(years, months, weeks, days, constrain)
                .ok_or_else(|| range(ctx))?;
            resolve_wall(
                ctx,
                &self.zone,
                DateTime { date, ..local },
                Disambiguation::Compatible,
                false,
            )?
        };
        epoch::check(ctx, ns + duration.time_nanos())
    }

    fn start(&self, ctx: &mut ExecCtx<'_, '_>, date: Date) -> JsResult<i128> {
        resolve_wall(
            ctx,
            &self.zone,
            DateTime {
                date,
                time: Time(0),
            },
            Disambiguation::Compatible,
            true,
        )
    }

    fn day_bounds(&self, ctx: &mut ExecCtx<'_, '_>) -> JsResult<(i128, i128)> {
        let day = self.local().date;
        let next = Date::from_days(day.days() + 1).unwrap();
        Ok((self.start(ctx, day)?, self.start(ctx, next)?))
    }
}

pub(in crate::builtins) static ZONED: [Native; 49] = [
    Native::constructor("ZonedDateTime", 2, construct),
    Native::getter("calendarId", date::<0>),
    Native::getter("timeZoneId", time_zone_id),
    Native::getter("era", date::<1>),
    Native::getter("eraYear", date::<15>),
    Native::getter("year", date::<2>),
    Native::getter("month", date::<3>),
    Native::getter("monthCode", date::<4>),
    Native::getter("day", date::<5>),
    Native::getter("hour", time::<4>),
    Native::getter("minute", time::<5>),
    Native::getter("second", time::<6>),
    Native::getter("millisecond", time::<7>),
    Native::getter("microsecond", time::<8>),
    Native::getter("nanosecond", time::<9>),
    Native::getter("epochMilliseconds", milliseconds),
    Native::getter("epochNanoseconds", nanoseconds),
    Native::getter("dayOfWeek", date::<6>),
    Native::getter("dayOfYear", date::<7>),
    Native::getter("weekOfYear", date::<8>),
    Native::getter("yearOfWeek", date::<9>),
    Native::getter("hoursInDay", hours_in_day),
    Native::getter("daysInWeek", date::<10>),
    Native::getter("daysInMonth", date::<11>),
    Native::getter("daysInYear", date::<12>),
    Native::getter("monthsInYear", date::<13>),
    Native::getter("inLeapYear", date::<14>),
    Native::getter("offset", offset),
    Native::getter("offsetNanoseconds", offset_nanoseconds),
    Native::method("with", 1, with),
    Native::method("withPlainTime", 0, with_plain_time),
    Native::method("withTimeZone", 1, with_zone),
    Native::method("withCalendar", 1, with_calendar),
    Native::method("add", 1, add::<false>),
    Native::method("subtract", 1, add::<true>),
    Native::method("until", 1, difference::<false>),
    Native::method("since", 1, difference::<true>),
    Native::method("round", 1, round_zoned),
    Native::method("equals", 1, equals),
    Native::method("toString", 0, to_string::<true>),
    #[cfg(not(feature = "intl-datetime"))]
    Native::method("toLocaleString", 0, to_string::<false>),
    #[cfg(feature = "intl-datetime")]
    Native::method(
        "toLocaleString",
        0,
        locale_string::<{ LocaleKind::Zoned as u8 }>,
    ),
    Native::method("toJSON", 0, to_string::<false>),
    Native::method("valueOf", 0, value_of),
    Native::method("startOfDay", 0, start_of_day),
    Native::method("getTimeZoneTransition", 1, transition),
    Native::method("toInstant", 0, to_instant),
    Native::method("toPlainDate", 0, to_plain::<0>),
    Native::method("toPlainTime", 0, to_plain::<1>),
    Native::method("toPlainDateTime", 0, to_plain::<2>),
];

pub(in crate::builtins) static ZONED_STATICS: [Native; 2] = [
    Native::method("from", 1, from),
    Native::method("compare", 2, compare),
];

pub(super) fn install<'s>(ctx: &mut ExecCtx<'_, 's>, namespace: Handle<'s>) -> JsResult<()> {
    install_class(
        ctx,
        namespace,
        family::ZONED_DATE_TIME,
        family::ZONED_DATE_TIME_PROTO,
        "Temporal.ZonedDateTime",
        &ZONED,
        &ZONED_STATICS,
    )
}

pub(super) fn make_zoned(
    ctx: &mut ExecCtx<'_, '_>,
    target: Option<ObjId>,
    ns: i128,
    zone: TimeZone,
    calendar: Calendar,
) -> JsResult<Value> {
    let ns = epoch::check(ctx, ns)?;
    let name = ctx.intern_str(zone.id().as_str())?;
    let data = ZonedDateTimeData {
        zoned: Zoned { ns, zone, calendar },
        name,
    };
    make(
        ctx,
        target,
        family::ZONED_DATE_TIME_PROTO,
        data,
        ObjectKind::ZonedDateTime,
    )
}

fn construct<'s>(ctx: &mut ExecCtx<'_, 's>, _: Handle<'s>, args: Args<'s>) -> JsResult<Value> {
    let target = ctx
        .new_target()
        .ok_or_else(|| ctx.throw_type_error("ZonedDateTime requires new"))?;
    let epoch = arg(ctx, args, 0)?;
    let ns = epoch::from_bigint(ctx, epoch)?;
    let item = arg(ctx, args, 1)?;
    let zone = zone::identifier(ctx, item)?;
    let cal = civil::ctor_calendar(ctx, args.get(2))?;
    make_zoned(ctx, Some(target), ns, zone, cal)
}

fn receiver<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>) -> JsResult<ZonedDateTimeData> {
    match object_data(ctx, this) {
        Some(ObjectData::ZonedDateTime(value)) => Ok((**value).clone()),
        _ => Err(incompatible(ctx)),
    }
}

fn date<'s, const FIELD: u8>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    _: Args<'s>,
) -> JsResult<Value> {
    let local = receiver(ctx, this)?.zoned.local();
    civil::date_field::<FIELD>(ctx, local.date)
}

fn time<'s, const FIELD: usize>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    _: Args<'s>,
) -> JsResult<Value> {
    let local = receiver(ctx, this)?.zoned.local();
    Ok(Value::int32(local.time.field(Unit::ALL[FIELD]) as i32))
}

fn time_zone_id<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>, _: Args<'s>) -> JsResult<Value> {
    let data = receiver(ctx, this)?;
    if let Some(name) = ctx.heap().dynamic_key_value(data.name) {
        Ok(name)
    } else {
        let name = ctx.new_string(data.zoned.zone.id().as_str())?;
        Ok(ctx.get(name))
    }
}

fn milliseconds<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>, _: Args<'s>) -> JsResult<Value> {
    Ok(epoch::millis(receiver(ctx, this)?.zoned.ns))
}

fn nanoseconds<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>, _: Args<'s>) -> JsResult<Value> {
    let ns = receiver(ctx, this)?.zoned.ns;
    epoch::bigint(ctx, ns)
}

fn offset<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>, _: Args<'s>) -> JsResult<Value> {
    let Zoned { ns, zone, .. } = receiver(ctx, this)?.zoned;
    let mut text = Text::new();
    write_offset(&mut text, zone.offset(ns)).unwrap();
    text.finish(ctx)
}

fn offset_nanoseconds<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    _: Args<'s>,
) -> JsResult<Value> {
    let Zoned { ns, zone, .. } = receiver(ctx, this)?.zoned;
    Ok(Value::number(zone.offset(ns) as f64))
}

fn hours_in_day<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>, _: Args<'s>) -> JsResult<Value> {
    let base = receiver(ctx, this)?.zoned;
    let (start, end) = base.day_bounds(ctx)?;
    Ok(Value::number((end - start) as f64 / HOUR as f64))
}

#[derive(Clone, Copy)]
enum OffsetOption {
    Use,
    Prefer,
    Ignore,
    Reject,
}

struct Resolution {
    how: Disambiguation,
    offset: OffsetOption,
    match_minutes: bool,
    start_of_day: bool,
}

impl Resolution {
    fn new(offset: OffsetOption) -> Self {
        Self {
            how: Disambiguation::Compatible,
            offset,
            match_minutes: false,
            start_of_day: false,
        }
    }
}

fn read_options<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    opts: Option<Handle<'s>>,
    mut resolution: Resolution,
) -> JsResult<(Resolution, bool)> {
    use OffsetOption::*;
    let opts = options(ctx, opts)?;
    resolution.how = zone::disambiguation(ctx, opts)?;
    resolution.offset = string_option(
        ctx,
        opts,
        "offset",
        &[
            ("use", Use),
            ("prefer", Prefer),
            ("ignore", Ignore),
            ("reject", Reject),
        ],
    )?
    .unwrap_or(resolution.offset);
    let constrain = overflow(ctx, opts)?;
    Ok((resolution, constrain))
}

pub(super) fn resolve_wall(
    ctx: &mut ExecCtx<'_, '_>,
    zone: &TimeZone,
    wall: DateTime,
    how: Disambiguation,
    start: bool,
) -> JsResult<i128> {
    if !wall.in_range() && !(start && wall.date.in_range()) {
        return Err(range(ctx));
    }
    zone::resolve(ctx, zone, wall.nanos(), how, start)
}

fn interpret(
    ctx: &mut ExecCtx<'_, '_>,
    zone: &TimeZone,
    wall: DateTime,
    given: Option<Offset>,
    resolution: Resolution,
) -> JsResult<i128> {
    let Resolution {
        how,
        offset: option,
        match_minutes,
        start_of_day,
    } = resolution;
    if given == Some(Offset::Z) {
        return epoch::check(ctx, wall.nanos());
    }
    if let Some(Offset::Numeric { nanos, has_seconds }) = given {
        let nanos = i128::from(nanos);
        if matches!(option, OffsetOption::Use) {
            return epoch::check(ctx, wall.nanos() - nanos);
        }
        if !matches!(option, OffsetOption::Ignore) {
            if wall.date.days().abs() > iso::DATE_MAX {
                return Err(range(ctx));
            }
            let result = zone.match_offset(
                wall.nanos(),
                |actual| {
                    actual == nanos
                        || match_minutes
                            && !has_seconds
                            && Mode::HalfExpand.round(actual, MINUTE) == Some(nanos)
                },
                &mut || zone::poll(ctx),
            );
            if let Some(instant) = result.map_err(|err| zone::zone_error(ctx, err))? {
                return epoch::check(ctx, instant);
            }
            if matches!(option, OffsetOption::Reject) {
                return Err(ctx.throw_range_error("Offset does not match the time zone"));
            }
        }
    }
    resolve_wall(ctx, zone, wall, how, start_of_day)
}

fn bag_offset<'s>(ctx: &mut ExecCtx<'_, 's>, bag: Handle<'s>) -> JsResult<Option<Offset>> {
    let raw = get(ctx, bag, "offset")?;
    if ctx.get(raw) == Value::UNDEFINED {
        return Ok(None);
    }
    let value = convert::to_primitive(ctx, raw, convert::PreferredType::String)?;
    let offset =
        string_id(value).ok_or_else(|| ctx.throw_type_error("Expected a string offset"))?;
    ctx.root(value)?;
    parse::read(ctx, offset, |i| parse::numeric_offset(i))?
        .map(Some)
        .ok_or_else(|| range(ctx))
}

struct ZonedFields {
    fields: Fields,
    offset: Option<Offset>,
    zone: Option<TimeZone>,
}

fn read_bag<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    bag: Handle<'s>,
    allow_missing_zone: bool,
) -> JsResult<ZonedFields> {
    let cal = calendar_from_fields(ctx, bag)?;
    let mut given = None;
    let mut zone = None;
    let fields = Fields::read_with::<2>(ctx, bag, cal, |ctx, name| {
        match name {
            "second" => given = bag_offset(ctx, bag)?,
            "year" => {
                let value = get(ctx, bag, "timeZone")?;
                if !allow_missing_zone || ctx.get(value) != Value::UNDEFINED {
                    zone = Some(zone::from_value(ctx, value)?);
                }
            }
            _ => {}
        }
        Ok(())
    })?;
    Ok(ZonedFields {
        fields,
        offset: given,
        zone,
    })
}

fn fields_to_local(
    ctx: &mut ExecCtx<'_, '_>,
    fields: &Fields,
    constrain: bool,
    base: Option<DateTime>,
) -> JsResult<DateTime> {
    let date = fields.date(ctx, constrain, base.map(|local| local.date))?;
    let time = fields.time(ctx, constrain, base.map_or(Time(0), |local| local.time))?;
    Ok(DateTime { date, time })
}

fn parsed(ctx: &mut ExecCtx<'_, '_>, id: StrId) -> JsResult<parse::Parsed> {
    let mut parsed = parse::read(ctx, id, |i| parse::iso(parse::Goal::DateTime, i))?
        .ok_or_else(|| range(ctx))?;
    let cal = annotation_calendar(ctx, id, parsed.calendar.take())?;
    parsed.date = parsed.date.map(|date| date.with_calendar(cal));
    Ok(parsed)
}

pub(super) fn relative<'s>(ctx: &mut ExecCtx<'_, 's>, item: Handle<'s>) -> JsResult<Relative> {
    match object_data(ctx, item) {
        Some(ObjectData::ZonedDateTime(data)) => return Ok(Relative::Zoned(data.zoned.clone())),
        Some(ObjectData::PlainDate(_) | ObjectData::PlainDateTime(_)) => {
            let date = civil::to_iso_date(ctx, item)?;
            return Ok(Relative::Plain(DateTime {
                date,
                time: Time(0),
            }));
        }
        _ => {}
    }
    let (wall, offset, zone, resolution) = if ctx.get(item).as_object().is_some() {
        let ZonedFields {
            fields,
            offset,
            zone,
        } = read_bag(ctx, item, true)?;
        let wall = fields_to_local(ctx, &fields, true, None)?;
        (wall, offset, zone, Resolution::new(OffsetOption::Reject))
    } else {
        let id = string_id(ctx.get(item)).ok_or_else(|| {
            ctx.throw_type_error("Expected a relative date, property bag or ISO string")
        })?;
        let parsed = parsed(ctx, id)?;
        let zone = parsed
            .zone
            .map(|span| zone::annotation(ctx, id, span))
            .transpose()?;
        if zone.is_none() && parsed.offset == Some(Offset::Z) {
            return Err(range(ctx));
        }
        let wall = DateTime {
            date: parsed.date.unwrap(),
            time: parsed.time.unwrap_or_default(),
        };
        (
            wall,
            parsed.offset,
            zone,
            Resolution {
                match_minutes: true,
                start_of_day: parsed.time.is_none(),
                ..Resolution::new(OffsetOption::Reject)
            },
        )
    };
    if let Some(zone) = zone {
        let ns = interpret(ctx, &zone, wall, offset, resolution)?;
        return Ok(Relative::Zoned(Zoned {
            ns,
            zone,
            calendar: wall.date.calendar,
        }));
    }
    if !wall.date.in_range() {
        return Err(range(ctx));
    }
    Ok(Relative::Plain(DateTime {
        time: Time(0),
        ..wall
    }))
}

fn extract<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    item: Handle<'s>,
    opts: Option<Handle<'s>>,
) -> JsResult<Zoned> {
    if let Some(ObjectData::ZonedDateTime(data)) = object_data(ctx, item) {
        let zoned = data.zoned.clone();
        read_options(ctx, opts, Resolution::new(OffsetOption::Reject))?;
        return Ok(zoned);
    }
    if ctx.get(item).as_object().is_some() {
        let ZonedFields {
            fields,
            offset,
            zone,
        } = read_bag(ctx, item, false)?;
        let zone = zone.unwrap();
        let (resolution, constrain) =
            read_options(ctx, opts, Resolution::new(OffsetOption::Reject))?;
        let wall = fields_to_local(ctx, &fields, constrain, None)?;
        let ns = interpret(ctx, &zone, wall, offset, resolution)?;
        return Ok(Zoned {
            ns,
            zone,
            calendar: wall.date.calendar,
        });
    }
    let id = string_id(ctx.get(item)).ok_or_else(|| {
        ctx.throw_type_error("Expected a ZonedDateTime, property bag or ISO string")
    })?;
    let parsed = parsed(ctx, id)?;
    let span = parsed.zone.ok_or_else(|| range(ctx))?;
    let zone = zone::annotation(ctx, id, span)?;
    let resolution = Resolution {
        match_minutes: true,
        start_of_day: parsed.time.is_none(),
        ..Resolution::new(OffsetOption::Reject)
    };
    let (resolution, _) = read_options(ctx, opts, resolution)?;
    let wall = DateTime {
        date: parsed.date.unwrap(),
        time: parsed.time.unwrap_or_default(),
    };
    let ns = interpret(ctx, &zone, wall, parsed.offset, resolution)?;
    Ok(Zoned {
        ns,
        zone,
        calendar: wall.date.calendar,
    })
}

fn from<'s>(ctx: &mut ExecCtx<'_, 's>, _: Handle<'s>, args: Args<'s>) -> JsResult<Value> {
    let item = arg(ctx, args, 0)?;
    let Zoned { ns, zone, calendar } = extract(ctx, item, args.get(1))?;
    make_zoned(ctx, None, ns, zone, calendar)
}

fn compare<'s>(ctx: &mut ExecCtx<'_, 's>, _: Handle<'s>, args: Args<'s>) -> JsResult<Value> {
    let a = arg(ctx, args, 0)?;
    let a = extract(ctx, a, None)?;
    let b = arg(ctx, args, 1)?;
    let b = extract(ctx, b, None)?;
    Ok(order(a.ns.cmp(&b.ns)))
}

fn equals<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>, args: Args<'s>) -> JsResult<Value> {
    let a = receiver(ctx, this)?.zoned;
    let b = arg(ctx, args, 0)?;
    let b = extract(ctx, b, None)?;
    Ok(Value::bool(
        a.ns == b.ns && a.calendar == b.calendar && a.zone.same(&b.zone),
    ))
}

fn with<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>, args: Args<'s>) -> JsResult<Value> {
    let base = receiver(ctx, this)?.zoned;
    let bag = arg(ctx, args, 0)?;
    civil::reject_calendar_or_zone(ctx, bag)?;
    let mut given = None;
    let fields = Fields::read_with::<2>(ctx, bag, base.calendar, |ctx, name| {
        if name == "second" {
            given = bag_offset(ctx, bag)?;
        }
        Ok(())
    })?;
    if fields.is_empty() && given.is_none() {
        return Err(ctx.throw_type_error("No partial Temporal fields"));
    }
    let (resolution, constrain) =
        read_options(ctx, args.get(1), Resolution::new(OffsetOption::Prefer))?;
    let wall = fields_to_local(ctx, &fields, constrain, Some(base.local()))?;
    let given = given.or(Some(Offset::Numeric {
        nanos: base.zone.offset(base.ns) as i64,
        has_seconds: true,
    }));
    let ns = interpret(ctx, &base.zone, wall, given, resolution)?;
    make_zoned(ctx, None, ns, base.zone, base.calendar)
}

fn with_plain_time<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    let base = receiver(ctx, this)?.zoned;
    let date = base.local().date;
    let ns = if let Some(item) = args
        .get(0)
        .filter(|&item| ctx.get(item) != Value::UNDEFINED)
    {
        let time = civil::to_iso_time(ctx, item)?;
        resolve_wall(
            ctx,
            &base.zone,
            DateTime { date, time },
            Disambiguation::Compatible,
            false,
        )?
    } else {
        base.start(ctx, date)?
    };
    make_zoned(ctx, None, ns, base.zone, base.calendar)
}

fn with_zone<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>, args: Args<'s>) -> JsResult<Value> {
    let base = receiver(ctx, this)?.zoned;
    let item = arg(ctx, args, 0)?;
    let zone = zone::from_value(ctx, item)?;
    make_zoned(ctx, None, base.ns, zone, base.calendar)
}

fn with_calendar<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    let base = receiver(ctx, this)?.zoned;
    let item = arg(ctx, args, 0)?;
    let cal = calendar(ctx, item, true)?;
    make_zoned(ctx, None, base.ns, base.zone, cal)
}

fn add<'s, const SUBTRACT: bool>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    let base = receiver(ctx, this)?.zoned;
    let item = arg(ctx, args, 0)?;
    let duration = duration::extract(ctx, item)?;
    let duration = if SUBTRACT {
        duration.negated()
    } else {
        duration
    };
    let constrain = overflow(ctx, args.get(1))?;
    let ns = base.add(ctx, duration, constrain)?;
    make_zoned(ctx, None, ns, base.zone, base.calendar)
}

fn difference<'s, const SINCE: bool>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    let from = receiver(ctx, this)?.zoned;
    let item = arg(ctx, args, 0)?;
    let to = extract(ctx, item, None)?;
    if from.calendar != to.calendar {
        return Err(ctx.throw_range_error("Temporal calendars must match"));
    }
    let opts = options(ctx, args.get(1))?;
    let largest = unit_option(ctx, opts, "largestUnit", true)?;
    let inc = increment(ctx, opts)?;
    let mode = rounding_mode(ctx, opts, Mode::Trunc)?;
    let smallest = unit_option(ctx, opts, "smallestUnit", false)?.unwrap_or(Unit::Nanosecond);
    let largest = largest.unwrap_or(Unit::Hour.min(smallest));
    if largest > smallest || smallest > Unit::Day && !smallest.valid_increment(inc, false) {
        return Err(range(ctx));
    }
    if largest <= Unit::Day && !from.zone.same(&to.zone) {
        return Err(ctx.throw_range_error("Calendar differences require matching time zones"));
    }
    if from.ns == to.ns {
        return duration::make_duration(ctx, None, Duration([0; 10]));
    }
    let result = difference_relative(
        ctx,
        &from,
        to.ns,
        largest,
        smallest,
        inc,
        mode.negate_if(SINCE),
    )?;
    duration::make_duration(ctx, None, if SINCE { result.negated() } else { result })
}

fn round_zoned<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>, args: Args<'s>) -> JsResult<Value> {
    let base = receiver(ctx, this)?.zoned;
    let item = arg(ctx, args, 0)?;
    let (unit, inc, mode) = instant::round_options(ctx, item)?;
    if unit < Unit::Day || !unit.valid_increment(inc, false) {
        return Err(range(ctx));
    }
    let ns = if unit == Unit::Nanosecond && inc == 1 {
        base.ns
    } else if unit == Unit::Day {
        let (start, end) = base.day_bounds(ctx)?;
        // A backward shift across midnight can put the instant after the next day's first start.
        let progress = base.ns.min(end - 1) - start;
        let rounded = mode.round(progress, end - start);
        start + rounded.ok_or_else(|| range(ctx))?
    } else {
        let local = base.local();
        let rounded = mode
            .round(i128::from(local.time.0), unit.nanos().unwrap() * inc)
            .ok_or_else(|| range(ctx))?;
        let wall = DateTime::from_nanos(i128::from(local.date.days()) * DAY + rounded).unwrap();
        let given = Some(Offset::Numeric {
            nanos: base.zone.offset(base.ns) as i64,
            has_seconds: true,
        });
        interpret(
            ctx,
            &base.zone,
            wall,
            given,
            Resolution::new(OffsetOption::Prefer),
        )?
    };
    make_zoned(ctx, None, ns, base.zone, base.calendar)
}

fn to_string<'s, const OPTIONS: bool>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    let base = receiver(ctx, this)?.zoned;
    let opts = options(ctx, if OPTIONS { args.get(0) } else { None })?;
    let cal = CalendarName::read(ctx, opts)?;
    let digits = fractional_digits(ctx, opts)?;
    let offset =
        string_option(ctx, opts, "offset", &[("auto", true), ("never", false)])?.unwrap_or(true);
    let mode = rounding_mode(ctx, opts, Mode::Trunc)?;
    let smallest = unit_option(ctx, opts, "smallestUnit", false)?;
    let zone = string_option(
        ctx,
        opts,
        "timeZoneName",
        &[("auto", Some("")), ("never", None), ("critical", Some("!"))],
    )?
    .unwrap_or(Some(""));
    if smallest.is_some_and(|unit| unit < Unit::Minute) {
        return Err(range(ctx));
    }
    let precision = Precision::from_options(smallest, digits);
    let ns =
        epoch::round_as_positive(mode, base.ns, precision.increment()).ok_or_else(|| range(ctx))?;
    let zone_offset = base.zone.offset(ns);
    let mut text = Text::new();
    format_date_time(&mut text, ns + zone_offset, precision);
    if offset {
        let offset = Mode::HalfExpand
            .round(zone_offset, MINUTE)
            .ok_or_else(|| range(ctx))?;
        write_offset(&mut text, offset).unwrap();
    }
    if let Some(flag) = zone {
        text.push(format_args!("[{flag}{}]", base.zone.id().as_str()));
    }
    cal.write(&mut text, base.calendar);
    text.finish(ctx)
}

fn start_of_day<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>, _: Args<'s>) -> JsResult<Value> {
    let base = receiver(ctx, this)?.zoned;
    let ns = base.start(ctx, base.local().date)?;
    make_zoned(ctx, None, ns, base.zone, base.calendar)
}

fn transition<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>, args: Args<'s>) -> JsResult<Value> {
    let base = receiver(ctx, this)?.zoned;
    let item = arg(ctx, args, 0)?;
    if ctx.get(item) == Value::UNDEFINED {
        return Err(ctx.throw_type_error("A direction is required"));
    }
    let next = if let Some(id) = string_id(ctx.get(item)) {
        if string_is(ctx, id, "next") {
            true
        } else if string_is(ctx, id, "previous") {
            false
        } else {
            return Err(range(ctx));
        }
    } else {
        let opts = options(ctx, Some(item))?;
        string_option(
            ctx,
            opts,
            "direction",
            &[("next", true), ("previous", false)],
        )?
        .ok_or_else(|| range(ctx))?
    };
    let result = base
        .zone
        .transition(base.ns, next, &mut || zone::poll(ctx))
        .map_err(|error| zone::zone_error(ctx, error))?;
    match result.filter(|ns| (-EPOCH_LIMIT..=EPOCH_LIMIT).contains(ns)) {
        Some(ns) => make_zoned(ctx, None, ns, base.zone, base.calendar),
        None => Ok(Value::NULL),
    }
}

fn to_instant<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>, _: Args<'s>) -> JsResult<Value> {
    let ns = receiver(ctx, this)?.zoned.ns;
    make_instant(ctx, None, ns)
}

fn to_plain<'s, const KIND: u8>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    _: Args<'s>,
) -> JsResult<Value> {
    let local = receiver(ctx, this)?.zoned.local();
    match KIND {
        0 => civil::make_date(ctx, None, local.date),
        1 => civil::make_time(ctx, None, local.time),
        _ => civil::make_date_time(ctx, None, local),
    }
}

pub(super) fn difference_relative(
    ctx: &mut ExecCtx<'_, '_>,
    from: &Zoned,
    to: i128,
    largest: Unit,
    smallest: Unit,
    inc: i128,
    mode: Mode,
) -> JsResult<Duration> {
    if largest >= Unit::Hour {
        let diff = mode
            .round(to - from.ns, smallest.nanos().unwrap() * inc)
            .ok_or_else(|| range(ctx))?;
        return Ok(Duration::from_time(diff, largest));
    }
    let weeks = largest == Unit::Week || smallest == Unit::Week;
    let (mut fields, anchor) = unrounded(ctx, from, to, largest, weeks)?;
    if smallest == Unit::Nanosecond && inc == 1 {
        return Ok(fields);
    }
    if smallest <= Unit::Day {
        let (low, nearer, farther) = rounding_window(ctx, from, to, fields, smallest, inc)?;
        fields = low;
        if let Some(farther) = farther {
            let width = (farther - nearer).abs();
            let index = fields.0[smallest as usize] / inc;
            let rounded = mode.round(index * width + to - nearer, width);
            if rounded.ok_or_else(|| range(ctx))? / width != index {
                if largest != smallest {
                    return Ok(unrounded(ctx, from, farther, largest, weeks)?.0);
                }
                fields.0[smallest as usize] += (farther - nearer).signum() * inc;
            }
        }
        return Ok(fields);
    }
    let sign = if to < from.ns { -1 } else { 1 };
    let mut next_fields = fields;
    next_fields.0[4..].fill(0);
    next_fields.0[3] += sign;
    let next = from.add(ctx, next_fields, true)?;
    let quantum = smallest.nanos().unwrap() * inc;
    let rounded = mode.round(to - anchor, quantum).ok_or_else(|| range(ctx))?;
    let beyond = rounded - (next - anchor);
    if beyond.signum() != -sign {
        let beyond = mode.round(beyond, quantum).ok_or_else(|| range(ctx))?;
        let end = epoch::check(ctx, next + beyond)?;
        return Ok(unrounded(ctx, from, end, largest, weeks)?.0);
    }
    fields.0[4..].copy_from_slice(&Duration::from_time(rounded, Unit::Hour).0[4..]);
    Ok(fields)
}

fn unrounded(
    ctx: &mut ExecCtx<'_, '_>,
    from: &Zoned,
    to: i128,
    largest: Unit,
    weeks: bool,
) -> JsResult<(Duration, i128)> {
    let direction = (to - from.ns).signum();
    if direction == 0 {
        return Ok((Duration([0; 10]), from.ns));
    }
    let start = from.local();
    let finish = from.local_at(to);
    if start.date == finish.date {
        return Ok((Duration::from_time(to - from.ns, Unit::Hour), from.ns));
    }
    let local_direction = i128::from(finish.time.0 - start.time.0).signum();
    let adjust = i64::from(local_direction == -direction);
    let limit = if direction > 0 { 2 } else { 1 };
    for correction in adjust..=limit {
        ctx.check_interrupt()?;
        let date = Date::from_days(finish.date.days() - direction as i64 * correction)
            .ok_or_else(|| range(ctx))?
            .with_calendar(from.calendar);
        let wall = DateTime {
            date,
            time: start.time,
        };
        let anchor = resolve_wall(ctx, &from.zone, wall, Disambiguation::Compatible, false)?;
        if (anchor - to).signum() != direction {
            let mut diff = duration::difference_unrounded(start, wall, largest, weeks);
            diff.0[4..].copy_from_slice(&Duration::from_time(to - anchor, Unit::Hour).0[4..]);
            return Ok((diff, anchor));
        }
    }
    Err(range(ctx))
}

pub(super) fn total_relative(
    ctx: &mut ExecCtx<'_, '_>,
    from: &Zoned,
    to: i128,
    unit: Unit,
) -> JsResult<f64> {
    if unit >= Unit::Hour {
        return duration::ratio(to - from.ns, unit.nanos().unwrap()).ok_or_else(|| range(ctx));
    }
    let (fields, _) = unrounded(ctx, from, to, unit, unit == Unit::Week)?;
    let (low, nearer, farther) = rounding_window(ctx, from, to, fields, unit, 1)?;
    let index = low.0[unit as usize];
    let Some(farther) = farther else {
        return Ok(index as f64);
    };
    let width = (farther - nearer).abs();
    duration::ratio(index * width + to - nearer, width).ok_or_else(|| range(ctx))
}

fn rounding_window(
    ctx: &mut ExecCtx<'_, '_>,
    from: &Zoned,
    to: i128,
    mut fields: Duration,
    smallest: Unit,
    inc: i128,
) -> JsResult<(Duration, i128, Option<i128>)> {
    fields.0[smallest as usize + 1..].fill(0);
    fields.0[smallest as usize] = fields.0[smallest as usize] / inc * inc;
    let nearer = from.add(ctx, fields, true)?;
    let direction = if to < from.ns { -1 } else { 1 };
    let mut farther = fields;
    farther.0[smallest as usize] += direction * inc;
    let farther = from.add(ctx, farther, true)?;
    if to == nearer {
        return Ok((fields, nearer, None));
    }
    // Going back from just after a skipped calendar day, the far end falls in the skipped day and
    // resolves forward onto the near end. The specification asserts the two ends differ, and
    // tc39/proposal-temporal#3310 is open on what to return instead, so an empty window throws.
    if farther == nearer {
        return Err(
            ctx.throw_range_error("Can't round across a calendar day the time zone skipped")
        );
    }
    Ok((fields, nearer, Some(farther)))
}
