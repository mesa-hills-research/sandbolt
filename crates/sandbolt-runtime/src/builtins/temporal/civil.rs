use super::duration::{self, Duration};
use super::iso::{Date, DateTime, Time};
use super::partial_date;
use super::round::{DAY, SECOND};
use super::*;

pub(in crate::builtins) static DATE: [Native; 32] = [
    Native::constructor("PlainDate", 3, construct_date),
    Native::getter("calendarId", date_get::<0, false>),
    Native::getter("era", date_get::<1, false>),
    Native::getter("eraYear", date_get::<15, false>),
    Native::getter("year", date_get::<2, false>),
    Native::getter("month", date_get::<3, false>),
    Native::getter("monthCode", date_get::<4, false>),
    Native::getter("day", date_get::<5, false>),
    Native::getter("dayOfWeek", date_get::<6, false>),
    Native::getter("dayOfYear", date_get::<7, false>),
    Native::getter("weekOfYear", date_get::<8, false>),
    Native::getter("yearOfWeek", date_get::<9, false>),
    Native::getter("daysInWeek", date_get::<10, false>),
    Native::getter("daysInMonth", date_get::<11, false>),
    Native::getter("daysInYear", date_get::<12, false>),
    Native::getter("monthsInYear", date_get::<13, false>),
    Native::getter("inLeapYear", date_get::<14, false>),
    Native::method("add", 1, add::<0, false>),
    Native::method("subtract", 1, add::<0, true>),
    Native::method("with", 1, with::<0>),
    Native::method("withCalendar", 1, with_calendar::<false>),
    Native::method("until", 1, difference::<0, false>),
    Native::method("since", 1, difference::<0, true>),
    Native::method("equals", 1, equals::<0>),
    Native::method("toPlainYearMonth", 0, to_partial_date::<true>),
    Native::method("toPlainMonthDay", 0, to_partial_date::<false>),
    Native::method("toPlainDateTime", 0, to_date_time),
    Native::method("toZonedDateTime", 1, date_to_zoned),
    Native::method("toString", 0, to_string::<0, true>),
    #[cfg(not(feature = "intl-datetime"))]
    Native::method("toLocaleString", 0, to_string::<0, false>),
    #[cfg(feature = "intl-datetime")]
    Native::method(
        "toLocaleString",
        0,
        locale_string::<{ LocaleKind::Date as u8 }>,
    ),
    Native::method("toJSON", 0, to_string::<0, false>),
    Native::method("valueOf", 0, value_of),
];

pub(in crate::builtins) static TIME: [Native; 18] = [
    Native::constructor("PlainTime", 0, construct_time),
    Native::getter("hour", time_get::<4, false>),
    Native::getter("minute", time_get::<5, false>),
    Native::getter("second", time_get::<6, false>),
    Native::getter("millisecond", time_get::<7, false>),
    Native::getter("microsecond", time_get::<8, false>),
    Native::getter("nanosecond", time_get::<9, false>),
    Native::method("add", 1, add::<1, false>),
    Native::method("subtract", 1, add::<1, true>),
    Native::method("with", 1, with::<1>),
    Native::method("until", 1, difference::<1, false>),
    Native::method("since", 1, difference::<1, true>),
    Native::method("round", 1, round_time::<false>),
    Native::method("equals", 1, equals::<1>),
    Native::method("toString", 0, to_string::<1, true>),
    #[cfg(not(feature = "intl-datetime"))]
    Native::method("toLocaleString", 0, to_string::<1, false>),
    #[cfg(feature = "intl-datetime")]
    Native::method(
        "toLocaleString",
        0,
        locale_string::<{ LocaleKind::Time as u8 }>,
    ),
    Native::method("toJSON", 0, to_string::<1, false>),
    Native::method("valueOf", 0, value_of),
];

pub(in crate::builtins) static DATE_TIME: [Native; 39] = [
    Native::constructor("PlainDateTime", 3, construct_date_time),
    Native::getter("calendarId", date_get::<0, true>),
    Native::getter("era", date_get::<1, true>),
    Native::getter("eraYear", date_get::<15, true>),
    Native::getter("year", date_get::<2, true>),
    Native::getter("month", date_get::<3, true>),
    Native::getter("monthCode", date_get::<4, true>),
    Native::getter("day", date_get::<5, true>),
    Native::getter("hour", time_get::<4, true>),
    Native::getter("minute", time_get::<5, true>),
    Native::getter("second", time_get::<6, true>),
    Native::getter("millisecond", time_get::<7, true>),
    Native::getter("microsecond", time_get::<8, true>),
    Native::getter("nanosecond", time_get::<9, true>),
    Native::getter("dayOfWeek", date_get::<6, true>),
    Native::getter("dayOfYear", date_get::<7, true>),
    Native::getter("weekOfYear", date_get::<8, true>),
    Native::getter("yearOfWeek", date_get::<9, true>),
    Native::getter("daysInWeek", date_get::<10, true>),
    Native::getter("daysInMonth", date_get::<11, true>),
    Native::getter("daysInYear", date_get::<12, true>),
    Native::getter("monthsInYear", date_get::<13, true>),
    Native::getter("inLeapYear", date_get::<14, true>),
    Native::method("with", 1, with::<2>),
    Native::method("withPlainTime", 0, with_plain_time),
    Native::method("withCalendar", 1, with_calendar::<true>),
    Native::method("add", 1, add::<2, false>),
    Native::method("subtract", 1, add::<2, true>),
    Native::method("until", 1, difference::<2, false>),
    Native::method("since", 1, difference::<2, true>),
    Native::method("round", 1, round_time::<true>),
    Native::method("equals", 1, equals::<2>),
    Native::method("toString", 0, to_string::<2, true>),
    #[cfg(not(feature = "intl-datetime"))]
    Native::method("toLocaleString", 0, to_string::<2, false>),
    #[cfg(feature = "intl-datetime")]
    Native::method(
        "toLocaleString",
        0,
        locale_string::<{ LocaleKind::DateTime as u8 }>,
    ),
    Native::method("toJSON", 0, to_string::<2, false>),
    Native::method("valueOf", 0, value_of),
    Native::method("toPlainDate", 0, to_date),
    Native::method("toPlainTime", 0, to_time),
    Native::method("toZonedDateTime", 1, date_time_to_zoned),
];

pub(in crate::builtins) static DATE_STATICS: [Native; 2] = [
    Native::method("from", 1, from::<0>),
    Native::method("compare", 2, compare::<0>),
];
pub(in crate::builtins) static TIME_STATICS: [Native; 2] = [
    Native::method("from", 1, from::<1>),
    Native::method("compare", 2, compare::<1>),
];
pub(in crate::builtins) static DATE_TIME_STATICS: [Native; 2] = [
    Native::method("from", 1, from::<2>),
    Native::method("compare", 2, compare::<2>),
];

pub(super) fn install<'s>(ctx: &mut ExecCtx<'_, 's>, namespace: Handle<'s>) -> JsResult<()> {
    install_class(
        ctx,
        namespace,
        family::PLAIN_DATE,
        family::PLAIN_DATE_PROTO,
        "Temporal.PlainDate",
        &DATE,
        &DATE_STATICS,
    )?;
    install_class(
        ctx,
        namespace,
        family::PLAIN_TIME,
        family::PLAIN_TIME_PROTO,
        "Temporal.PlainTime",
        &TIME,
        &TIME_STATICS,
    )?;
    install_class(
        ctx,
        namespace,
        family::PLAIN_DATE_TIME,
        family::PLAIN_DATE_TIME_PROTO,
        "Temporal.PlainDateTime",
        &DATE_TIME,
        &DATE_TIME_STATICS,
    )
}

pub(super) fn make_date(
    ctx: &mut ExecCtx<'_, '_>,
    target: Option<ObjId>,
    date: Date,
) -> JsResult<Value> {
    if !date.in_range() {
        return Err(range(ctx));
    }
    make(
        ctx,
        target,
        family::PLAIN_DATE_PROTO,
        PlainDateData(date),
        ObjectKind::PlainDate,
    )
}

pub(super) fn make_time(
    ctx: &mut ExecCtx<'_, '_>,
    target: Option<ObjId>,
    time: Time,
) -> JsResult<Value> {
    make(
        ctx,
        target,
        family::PLAIN_TIME_PROTO,
        PlainTimeData(time),
        ObjectKind::PlainTime,
    )
}

pub(super) fn make_date_time(
    ctx: &mut ExecCtx<'_, '_>,
    target: Option<ObjId>,
    dt: DateTime,
) -> JsResult<Value> {
    if !dt.in_range() {
        return Err(range(ctx));
    }
    make(
        ctx,
        target,
        family::PLAIN_DATE_TIME_PROTO,
        PlainDateTimeData(dt),
        ObjectKind::PlainDateTime,
    )
}

fn construct_date<'s>(ctx: &mut ExecCtx<'_, 's>, _: Handle<'s>, args: Args<'s>) -> JsResult<Value> {
    let target = new_target(ctx)?;
    let year = integer_arg(ctx, args, 0)?;
    let month = integer_arg(ctx, args, 1)?;
    let day = integer_arg(ctx, args, 2)?;
    let cal = ctor_calendar(ctx, args.get(3))?;
    let date = Date::new(year, month, day, false)
        .ok_or_else(|| range(ctx))?
        .with_calendar(cal);
    make_date(ctx, Some(target), date)
}

fn construct_time<'s>(ctx: &mut ExecCtx<'_, 's>, _: Handle<'s>, args: Args<'s>) -> JsResult<Value> {
    let target = new_target(ctx)?;
    let time = Time::new(ctor_time(ctx, args, 0)?, false).ok_or_else(|| range(ctx))?;
    make_time(ctx, Some(target), time)
}

fn construct_date_time<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    _: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    let target = new_target(ctx)?;
    let year = integer_arg(ctx, args, 0)?;
    let month = integer_arg(ctx, args, 1)?;
    let day = integer_arg(ctx, args, 2)?;
    let time = ctor_time(ctx, args, 3)?;
    let cal = ctor_calendar(ctx, args.get(9))?;
    let date = Date::new(year, month, day, false)
        .ok_or_else(|| range(ctx))?
        .with_calendar(cal);
    let time = Time::new(time, false).ok_or_else(|| range(ctx))?;
    make_date_time(ctx, Some(target), DateTime { date, time })
}

pub(super) fn new_target(ctx: &mut ExecCtx<'_, '_>) -> JsResult<ObjId> {
    ctx.new_target()
        .ok_or_else(|| ctx.throw_type_error("Temporal constructor requires new"))
}

pub(super) fn ctor_calendar<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    value: Option<Handle<'s>>,
) -> JsResult<Calendar> {
    if let Some(value) = value.filter(|&v| ctx.get(v) != Value::UNDEFINED) {
        calendar(ctx, value, false)
    } else {
        Ok(Calendar::Iso)
    }
}

fn ctor_time<'s>(ctx: &mut ExecCtx<'_, 's>, args: Args<'s>, start: usize) -> JsResult<[i64; 6]> {
    let mut fields = [0; 6];
    for (i, cell) in fields.iter_mut().enumerate() {
        if let Some(value) = args
            .get(start + i)
            .filter(|&value| ctx.get(value) != Value::UNDEFINED)
        {
            *cell = integer(ctx, value)?;
        }
    }
    Ok(fields)
}

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
enum Civil {
    Date(Date),
    Time(Time),
    DateTime(DateTime),
}

impl Civil {
    fn make(self, ctx: &mut ExecCtx<'_, '_>) -> JsResult<Value> {
        match self {
            Self::Date(d) => make_date(ctx, None, d),
            Self::Time(t) => make_time(ctx, None, t),
            Self::DateTime(dt) => make_date_time(ctx, None, dt),
        }
    }
    fn date(self) -> Date {
        match self {
            Self::Date(d) => d,
            Self::DateTime(dt) => dt.date,
            _ => unreachable!(),
        }
    }
    fn calendar(self) -> Calendar {
        match self {
            Self::Date(d) => d.calendar,
            Self::DateTime(dt) => dt.date.calendar,
            Self::Time(_) => Calendar::Iso,
        }
    }
    fn time(self) -> Time {
        match self {
            Self::Time(t) => t,
            Self::DateTime(dt) => dt.time,
            Self::Date(_) => Time(0),
        }
    }
    fn nanos(self) -> i128 {
        match self {
            Self::Date(d) => i128::from(d.days()) * DAY,
            Self::Time(t) => i128::from(t.0),
            Self::DateTime(dt) => dt.nanos(),
        }
    }
}

fn receiver<'s, const KIND: u8>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>) -> JsResult<Civil> {
    match (KIND, object_data(ctx, this)) {
        (0, Some(ObjectData::PlainDate(value))) => Ok(Civil::Date(value.0)),
        (1, Some(ObjectData::PlainTime(value))) => Ok(Civil::Time(value.0)),
        (2, Some(ObjectData::PlainDateTime(value))) => Ok(Civil::DateTime(value.0)),
        _ => Err(incompatible(ctx)),
    }
}

fn date_get<'s, const FIELD: u8, const DATETIME: bool>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    _: Args<'s>,
) -> JsResult<Value> {
    let date = if DATETIME {
        receiver::<2>(ctx, this)?
    } else {
        receiver::<0>(ctx, this)?
    }
    .date();
    date_field::<FIELD>(ctx, date)
}

pub(super) fn date_field<const FIELD: u8>(
    ctx: &mut ExecCtx<'_, '_>,
    date: Date,
) -> JsResult<Value> {
    if FIELD == 0 {
        let s = ctx.new_string(date.calendar.id())?;
        return Ok(ctx.get(s));
    }
    #[cfg(feature = "intl-calendars")]
    if date.calendar != Calendar::Iso {
        let f = date.calendar.fields(date.days());
        let n = match FIELD {
            1 => {
                let Some(era) = f.era else {
                    return Ok(Value::UNDEFINED);
                };
                let s = ctx.new_string(era)?;
                return Ok(ctx.get(s));
            }
            15 => return Ok(f.era_year.map_or(Value::UNDEFINED, Value::int32)),
            2 => f.year,
            3 => i32::from(f.month),
            4 => {
                let mut text = Text::new();
                let leap = if f.month_code.leap { "L" } else { "" };
                text.push(format_args!("M{:02}{leap}", f.month_code.number));
                return text.finish(ctx);
            }
            5 => i32::from(f.day),
            6 => date.weekday() as i32,
            7 => i32::from(f.day_of_year),
            8 | 9 => return Ok(Value::UNDEFINED),
            10 => 7,
            11 => i32::from(f.days_in_month),
            12 => i32::from(f.days_in_year),
            13 => i32::from(f.months_in_year),
            14 => return Ok(Value::bool(f.in_leap_year)),
            _ => unreachable!(),
        };
        return Ok(Value::int32(n));
    }
    let leap = iso::leap(date.year);
    let n = match FIELD {
        1 | 15 => return Ok(Value::UNDEFINED),
        2 => i64::from(date.year),
        3 => i64::from(date.month),
        4 => {
            let mut text = Text::new();
            text.push(format_args!("M{:02}", date.month));
            return text.finish(ctx);
        }
        5 => i64::from(date.day),
        6 => date.weekday(),
        7 => date.day_of_year(),
        8 => date.week().0,
        9 => i64::from(date.week().1),
        10 => 7,
        11 => i64::from(iso::month_days(date.year, date.month)),
        12 => 365 + i64::from(leap),
        13 => 12,
        14 => return Ok(Value::bool(leap)),
        _ => unreachable!(),
    };
    Ok(Value::int32(n as i32))
}

fn time_get<'s, const FIELD: usize, const DATETIME: bool>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    _: Args<'s>,
) -> JsResult<Value> {
    let time = if DATETIME {
        receiver::<2>(ctx, this)?
    } else {
        receiver::<1>(ctx, this)?
    }
    .time();
    Ok(Value::int32(time.field(Unit::ALL[FIELD]) as i32))
}

#[derive(Default)]
pub(super) struct Fields {
    pub(super) calendar: Calendar,
    pub(super) year: Option<f64>,
    pub(super) month: Option<i64>,
    pub(super) month_code: Option<StrId>,
    #[cfg(feature = "intl-calendars")]
    pub(super) era: Option<StrId>,
    #[cfg(feature = "intl-calendars")]
    pub(super) era_year: Option<i64>,
    pub(super) day: Option<i64>,
    time: [Option<i64>; 6],
}

impl Fields {
    pub(super) const DATE: &[&str] = &["day", "month", "monthCode", "year"];
    pub(super) const YEAR_MONTH: &[&str] = &["month", "monthCode", "year"];

    fn read<'s, const KIND: u8>(
        ctx: &mut ExecCtx<'_, 's>,
        bag: Handle<'s>,
        cal: Calendar,
    ) -> JsResult<Self> {
        Self::read_with::<KIND>(ctx, bag, cal, |_, _| Ok(()))
    }

    pub(super) fn read_names<'s>(
        ctx: &mut ExecCtx<'_, 's>,
        bag: Handle<'s>,
        cal: Calendar,
        names: &[&str],
    ) -> JsResult<Self> {
        Self::read_names_with(ctx, bag, cal, names, |_, _| Ok(()))
    }

    pub(super) fn read_with<'s, const KIND: u8>(
        ctx: &mut ExecCtx<'_, 's>,
        bag: Handle<'s>,
        cal: Calendar,
        before: impl FnMut(&mut ExecCtx<'_, 's>, &str) -> JsResult<()>,
    ) -> JsResult<Self> {
        let names = match KIND {
            0 => Self::DATE,
            1 => &[
                "hour",
                "microsecond",
                "millisecond",
                "minute",
                "nanosecond",
                "second",
            ],
            _ => &[
                "day",
                "hour",
                "microsecond",
                "millisecond",
                "minute",
                "month",
                "monthCode",
                "nanosecond",
                "second",
                "year",
            ],
        };
        Self::read_names_with(ctx, bag, cal, names, before)
    }

    fn read_names_with<'s>(
        ctx: &mut ExecCtx<'_, 's>,
        bag: Handle<'s>,
        cal: Calendar,
        names: &[&str],
        mut before: impl FnMut(&mut ExecCtx<'_, 's>, &str) -> JsResult<()>,
    ) -> JsResult<Self> {
        let mut result = Self {
            calendar: cal,
            ..Self::default()
        };
        let eras = if cal.has_eras() && names.contains(&"year") {
            &["era", "eraYear"][..]
        } else {
            &[]
        };
        let era_at = names.partition_point(|name| *name < "era");
        for name in names[..era_at]
            .iter()
            .chain(eras)
            .chain(&names[era_at..])
            .copied()
        {
            before(ctx, name)?;
            let value = get(ctx, bag, name)?;
            if ctx.get(value) == Value::UNDEFINED {
                continue;
            }
            if name == "monthCode" || name == "era" {
                let raw = convert::to_primitive(ctx, value, convert::PreferredType::String)?;
                let Some(code) = string_id(raw) else {
                    return Err(ctx.throw_type_error("Expected a string for a Temporal field"));
                };
                ctx.root(raw)?;
                #[cfg(feature = "intl-calendars")]
                if name == "era" {
                    result.era = Some(code);
                    continue;
                }
                validate_month_code_syntax(ctx, code)?;
                result.month_code = Some(code);
                continue;
            }
            if name == "year" {
                result.year = Some(integer_truncation(ctx, value)?);
                continue;
            }
            let n = integer(ctx, value)?;
            match name {
                "day" | "month" if n < 1 => return Err(range(ctx)),
                #[cfg(feature = "intl-calendars")]
                "eraYear" => result.era_year = Some(n),
                "day" => result.day = Some(n),
                "month" => result.month = Some(n),
                "hour" => result.time[0] = Some(n),
                "minute" => result.time[1] = Some(n),
                "second" => result.time[2] = Some(n),
                "millisecond" => result.time[3] = Some(n),
                "microsecond" => result.time[4] = Some(n),
                "nanosecond" => result.time[5] = Some(n),
                _ => unreachable!(),
            }
        }
        Ok(result)
    }

    pub(super) fn is_empty(&self) -> bool {
        #[cfg(feature = "intl-calendars")]
        if self.era.is_some() || self.era_year.is_some() {
            return false;
        }
        self.year.is_none()
            && self.month.is_none()
            && self.month_code.is_none()
            && self.day.is_none()
            && self.time.iter().all(Option::is_none)
    }

    pub(super) fn date(
        &self,
        ctx: &mut ExecCtx<'_, '_>,
        constrain: bool,
        base: Option<Date>,
    ) -> JsResult<Date> {
        let missing =
            |ctx: &mut ExecCtx<'_, '_>| ctx.throw_type_error("Missing Temporal date field");
        #[cfg(feature = "intl-calendars")]
        if self.calendar != Calendar::Iso {
            return self.calendar_date(ctx, constrain, base);
        }
        let year = self
            .year
            .map(|year| year as i64)
            .or(base.map(|date| i64::from(date.year)))
            .ok_or_else(|| missing(ctx))?;
        let day = self
            .day
            .or(base.map(|date| i64::from(date.day)))
            .ok_or_else(|| missing(ctx))?;
        let mut month = self.month;
        if let Some(code) = self.month_code {
            let mut units = ctx.heap().string_units(code).skip(1);
            let code =
                (units.next().unwrap() - b'0' as u16) * 10 + units.next().unwrap() - b'0' as u16;
            if units.next().is_some()
                || !(1..=12).contains(&code)
                || month.is_some_and(|m| m != i64::from(code))
            {
                return Err(range(ctx));
            }
            month = Some(i64::from(code));
        }
        let month = month
            .or(base.map(|date| i64::from(date.month)))
            .ok_or_else(|| missing(ctx))?;
        Date::new(year, month, day, constrain).ok_or_else(|| range(ctx))
    }

    #[cfg(feature = "intl-calendars")]
    pub(super) fn calendar_year(&self, ctx: &mut ExecCtx<'_, '_>) -> JsResult<Option<i32>> {
        let year = self.year.map(|y| y as i64);
        let resolved = match (self.era, self.era_year) {
            (Some(era), Some(era_year)) => {
                let mut bytes = [0; 32];
                let len = ctx.heap().string(era).len() as usize;
                let text = bytes.get_mut(..len).and_then(|out| {
                    for (dst, src) in out.iter_mut().zip(ctx.heap().string_units(era)) {
                        *dst = u8::try_from(src).ok()?;
                    }
                    std::str::from_utf8(out).ok()
                });
                let y = text
                    .and_then(|s| self.calendar.year_from_era(s, era_year))
                    .ok_or_else(|| range(ctx))?;
                if year.is_some_and(|v| v != y) {
                    return Err(range(ctx));
                }
                Some(y)
            }
            (None, None) => year,
            _ => return Err(ctx.throw_type_error("Specify both era and eraYear")),
        };
        resolved
            .map(|year| i32::try_from(year).map_err(|_| range(ctx)))
            .transpose()
    }

    #[cfg(feature = "intl-calendars")]
    pub(super) fn code(&self, ctx: &ExecCtx<'_, '_>) -> Option<sandbolt_intl::calendar::MonthCode> {
        let mut units = ctx.heap().string_units(self.month_code?).skip(1);
        let digit = |unit| (unit - u16::from(b'0')) as u8;
        Some(sandbolt_intl::calendar::MonthCode {
            number: digit(units.next().unwrap()) * 10 + digit(units.next().unwrap()),
            leap: units.next().is_some(),
        })
    }

    #[cfg(feature = "intl-calendars")]
    fn calendar_date(
        &self,
        ctx: &mut ExecCtx<'_, '_>,
        constrain: bool,
        base: Option<Date>,
    ) -> JsResult<Date> {
        let missing =
            |ctx: &mut ExecCtx<'_, '_>| ctx.throw_type_error("Missing Temporal date field");
        let cal = self.calendar;
        let base = base.map(|date| cal.fields(date.days()));
        let code = self.code(ctx).or_else(|| {
            self.month
                .is_none()
                .then(|| base.map(|f| f.month_code))
                .flatten()
        });
        let day = self
            .day
            .or(base.map(|f| i64::from(f.day)))
            .ok_or_else(|| missing(ctx))?;
        if self.month.is_none() && code.is_none() {
            return Err(missing(ctx));
        }
        let year = self
            .calendar_year(ctx)?
            .or(base.map(|f| f.year))
            .ok_or_else(|| missing(ctx))?;
        if !cal.year_intersects(year, iso::DATE_MIN, iso::DATE_MAX) {
            return Err(range(ctx));
        }
        let epoch = cal
            .resolve_month(year, self.month, code, constrain)
            .and_then(|month| cal.date(year, month, day, constrain))
            .ok_or_else(|| range(ctx))?;
        Ok(Date::from_days(epoch)
            .ok_or_else(|| range(ctx))?
            .with_calendar(cal))
    }

    pub(super) fn time(
        &self,
        ctx: &mut ExecCtx<'_, '_>,
        constrain: bool,
        base: Time,
    ) -> JsResult<Time> {
        let values =
            std::array::from_fn(|i| self.time[i].unwrap_or_else(|| base.field(Unit::TIME[i])));
        Time::new(values, constrain).ok_or_else(|| range(ctx))
    }
}

fn validate_month_code_syntax(ctx: &mut ExecCtx<'_, '_>, code: StrId) -> JsResult<()> {
    let mut units = ctx.heap().string_units(code);
    let valid = units.next() == Some(b'M' as u16)
        && (0..2).all(|_| {
            units
                .next()
                .and_then(|u| u8::try_from(u).ok())
                .is_some_and(|b| b.is_ascii_digit())
        })
        && match units.next() {
            None => true,
            Some(u) if u == b'L' as u16 => units.next().is_none(),
            _ => false,
        };
    if valid { Ok(()) } else { Err(range(ctx)) }
}

fn extract<'s, const KIND: u8>(
    ctx: &mut ExecCtx<'_, 's>,
    item: Handle<'s>,
    opts: Option<Handle<'s>>,
) -> JsResult<Civil> {
    let fast = match (KIND, object_data(ctx, item)) {
        (0, Some(ObjectData::ZonedDateTime(value))) => Some(Civil::Date(value.zoned.local().date)),
        (1, Some(ObjectData::ZonedDateTime(value))) => Some(Civil::Time(value.zoned.local().time)),
        (2, Some(ObjectData::ZonedDateTime(value))) => Some(Civil::DateTime(value.zoned.local())),
        (0, Some(ObjectData::PlainDate(value))) => Some(Civil::Date(value.0)),
        (0, Some(ObjectData::PlainDateTime(value))) => Some(Civil::Date(value.0.date)),
        (1, Some(ObjectData::PlainTime(value))) => Some(Civil::Time(value.0)),
        (1, Some(ObjectData::PlainDateTime(value))) => Some(Civil::Time(value.0.time)),
        (2, Some(ObjectData::PlainDateTime(value))) => Some(Civil::DateTime(value.0)),
        (2, Some(ObjectData::PlainDate(value))) => Some(Civil::DateTime(DateTime {
            date: value.0,
            time: Time(0),
        })),
        _ => None,
    };
    if let Some(value) = fast {
        overflow(ctx, opts)?;
        return Ok(value);
    }
    if ctx.get(item).as_object().is_some() {
        let cal = if KIND != 1 {
            calendar_from_fields(ctx, item)?
        } else {
            Calendar::Iso
        };
        let fields = Fields::read::<KIND>(ctx, item, cal)?;
        if KIND == 1 && fields.is_empty() {
            return Err(ctx.throw_type_error("No Temporal time fields"));
        }
        let constrain = overflow(ctx, opts)?;
        return match KIND {
            0 => Ok(Civil::Date(fields.date(ctx, constrain, None)?)),
            1 => Ok(Civil::Time(fields.time(ctx, constrain, Time(0))?)),
            _ => Ok(Civil::DateTime(DateTime {
                date: fields.date(ctx, constrain, None)?,
                time: fields.time(ctx, constrain, Time(0))?,
            })),
        };
    }
    let Some(id) = string_id(ctx.get(item)) else {
        return Err(ctx.throw_type_error("Expected a Temporal string or object"));
    };
    let goal = if KIND == 1 {
        parse::Goal::Time
    } else {
        parse::Goal::DateTime
    };
    let parsed =
        parse::read(ctx, id, |input| parse::iso(goal, input))?.ok_or_else(|| range(ctx))?;
    if parsed.offset == Some(parse::Offset::Z) {
        return Err(range(ctx));
    }
    let cal = if KIND != 1 {
        annotation_calendar(ctx, id, parsed.calendar)?
    } else {
        Calendar::Iso
    };
    overflow(ctx, opts)?;
    Ok(match KIND {
        0 => Civil::Date(parsed.date.unwrap().with_calendar(cal)),
        1 => Civil::Time(parsed.time.unwrap()),
        _ => Civil::DateTime(DateTime {
            date: parsed.date.unwrap().with_calendar(cal),
            time: parsed.time.unwrap_or_default(),
        }),
    })
}

fn checked(ctx: &mut ExecCtx<'_, '_>, value: Civil) -> JsResult<Civil> {
    match value {
        Civil::Date(date) if !date.in_range() => Err(range(ctx)),
        Civil::DateTime(dt) if !dt.in_range() => Err(range(ctx)),
        _ => Ok(value),
    }
}

pub(super) fn to_iso_date<'s>(ctx: &mut ExecCtx<'_, 's>, item: Handle<'s>) -> JsResult<Date> {
    let value = extract::<0>(ctx, item, None)?;
    Ok(checked(ctx, value)?.date())
}

fn from<'s, const KIND: u8>(
    ctx: &mut ExecCtx<'_, 's>,
    _: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    let item = arg(ctx, args, 0)?;
    extract::<KIND>(ctx, item, args.get(1))?.make(ctx)
}

fn compare<'s, const KIND: u8>(
    ctx: &mut ExecCtx<'_, 's>,
    _: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    let one = arg(ctx, args, 0)?;
    let two = arg(ctx, args, 1)?;
    let one = extract::<KIND>(ctx, one, None)?;
    let one = checked(ctx, one)?;
    let two = extract::<KIND>(ctx, two, None)?;
    Ok(order(one.nanos().cmp(&checked(ctx, two)?.nanos())))
}

fn equals<'s, const KIND: u8>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    let one = receiver::<KIND>(ctx, this)?;
    let two = arg(ctx, args, 0)?;
    let two = extract::<KIND>(ctx, two, None)?;
    Ok(Value::bool(one == checked(ctx, two)?))
}

pub(super) fn reject_calendar_or_zone<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    bag: Handle<'s>,
) -> JsResult<()> {
    if ctx.get(bag).as_object().is_none()
        || matches!(
            object_data(ctx, bag),
            Some(
                ObjectData::PlainDate(_)
                    | ObjectData::PlainDateTime(_)
                    | ObjectData::PlainTime(_)
                    | ObjectData::PlainYearMonth(_)
                    | ObjectData::PlainMonthDay(_)
                    | ObjectData::ZonedDateTime(_)
            )
        )
    {
        return Err(ctx.throw_type_error("Expected partial Temporal fields"));
    }
    for field in ["calendar", "timeZone"] {
        let value = get(ctx, bag, field)?;
        if ctx.get(value) != Value::UNDEFINED {
            return Err(ctx.throw_type_error(
                "Partial Temporal fields cannot specify a calendar or time zone",
            ));
        }
    }
    Ok(())
}

fn with<'s, const KIND: u8>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    let value = receiver::<KIND>(ctx, this)?;
    let bag = arg(ctx, args, 0)?;
    reject_calendar_or_zone(ctx, bag)?;
    let fields = Fields::read::<KIND>(ctx, bag, value.calendar())?;
    if fields.is_empty() {
        return Err(ctx.throw_type_error("No partial Temporal fields"));
    }
    let constrain = overflow(ctx, args.get(1))?;
    match value {
        Civil::Date(date) => Civil::Date(fields.date(ctx, constrain, Some(date))?),
        Civil::Time(time) => Civil::Time(fields.time(ctx, constrain, time)?),
        Civil::DateTime(dt) => Civil::DateTime(DateTime {
            date: fields.date(ctx, constrain, Some(dt.date))?,
            time: fields.time(ctx, constrain, dt.time)?,
        }),
    }
    .make(ctx)
}

fn with_calendar<'s, const DATETIME: bool>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    let value = if DATETIME {
        receiver::<2>(ctx, this)?
    } else {
        receiver::<0>(ctx, this)?
    };
    let cal = arg(ctx, args, 0)?;
    let cal = calendar(ctx, cal, true)?;
    match value {
        Civil::Date(date) => Civil::Date(date.with_calendar(cal)),
        Civil::DateTime(dt) => Civil::DateTime(DateTime {
            date: dt.date.with_calendar(cal),
            ..dt
        }),
        Civil::Time(_) => unreachable!(),
    }
    .make(ctx)
}

fn optional_time<'s>(ctx: &mut ExecCtx<'_, 's>, args: Args<'s>) -> JsResult<Time> {
    let Some(value) = args.get(0).filter(|&v| ctx.get(v) != Value::UNDEFINED) else {
        return Ok(Time(0));
    };
    to_iso_time(ctx, value)
}

pub(super) fn to_iso_time<'s>(ctx: &mut ExecCtx<'_, 's>, value: Handle<'s>) -> JsResult<Time> {
    Ok(extract::<1>(ctx, value, None)?.time())
}

fn date_to_zoned<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    use crate::builtins::time_zone::Disambiguation::Compatible;
    let date = receiver::<0>(ctx, this)?.date();
    let item = arg(ctx, args, 0)?;
    let (tz, time) = if ctx.get(item).as_object().is_some() {
        let zone = get(ctx, item, "timeZone")?;
        if ctx.get(zone) == Value::UNDEFINED {
            (zone::from_value(ctx, item)?, None)
        } else {
            let tz = zone::from_value(ctx, zone)?;
            let time = get(ctx, item, "plainTime")?;
            let time = if ctx.get(time) == Value::UNDEFINED {
                None
            } else {
                Some(to_iso_time(ctx, time)?)
            };
            (tz, time)
        }
    } else {
        (zone::from_value(ctx, item)?, None)
    };
    let local = DateTime {
        date,
        time: time.unwrap_or_default(),
    };
    let ns = zoned::resolve_wall(ctx, &tz, local, Compatible, time.is_none())?;
    zoned::make_zoned(ctx, None, ns, tz, local.date.calendar)
}

fn date_time_to_zoned<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    let Civil::DateTime(local) = receiver::<2>(ctx, this)? else {
        unreachable!()
    };
    let item = arg(ctx, args, 0)?;
    let tz = zone::from_value(ctx, item)?;
    let opts = options(ctx, args.get(1))?;
    let disambiguation = zone::disambiguation(ctx, opts)?;
    let ns = zoned::resolve_wall(ctx, &tz, local, disambiguation, false)?;
    zoned::make_zoned(ctx, None, ns, tz, local.date.calendar)
}

fn to_date_time<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    let date = receiver::<0>(ctx, this)?.date();
    let time = optional_time(ctx, args)?;
    make_date_time(ctx, None, DateTime { date, time })
}

fn with_plain_time<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    let date = receiver::<2>(ctx, this)?.date();
    let time = optional_time(ctx, args)?;
    make_date_time(ctx, None, DateTime { date, time })
}

fn to_date<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>, _: Args<'s>) -> JsResult<Value> {
    let date = receiver::<2>(ctx, this)?.date();
    make_date(ctx, None, date)
}

fn to_time<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>, _: Args<'s>) -> JsResult<Value> {
    let time = receiver::<2>(ctx, this)?.time();
    make_time(ctx, None, time)
}

fn to_partial_date<'s, const YEAR_MONTH: bool>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    _: Args<'s>,
) -> JsResult<Value> {
    let date = receiver::<0>(ctx, this)?.date();
    let date = partial_date::canonical::<YEAR_MONTH>(ctx, date, true)?;
    partial_date::make::<YEAR_MONTH>(ctx, None, date)
}

fn add<'s, const KIND: u8, const SUBTRACT: bool>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    let value = receiver::<KIND>(ctx, this)?;
    let item = arg(ctx, args, 0)?;
    let mut fields = duration::extract(ctx, item)?;
    if SUBTRACT {
        fields = fields.negated();
    }
    let time = fields.time_nanos();
    let [years, months, weeks, days, ..] = fields.0;
    match value {
        Civil::Date(date) => {
            let constrain = overflow(ctx, args.get(1))?;
            let date = date
                .add(years, months, weeks, days + time / DAY, constrain)
                .ok_or_else(|| range(ctx))?;
            make_date(ctx, None, date)
        }
        Civil::Time(base) => make_time(
            ctx,
            None,
            Time((i128::from(base.0) + time).rem_euclid(DAY) as i64),
        ),
        Civil::DateTime(dt) => {
            let constrain = overflow(ctx, args.get(1))?;
            let nanos = i128::from(dt.time.0) + time;
            let date = dt
                .date
                .add(
                    years,
                    months,
                    weeks,
                    days + nanos.div_euclid(DAY),
                    constrain,
                )
                .ok_or_else(|| range(ctx))?;
            make_date_time(
                ctx,
                None,
                DateTime {
                    date,
                    time: Time(nanos.rem_euclid(DAY) as i64),
                },
            )
        }
    }
}

fn difference<'s, const KIND: u8, const SINCE: bool>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    let from = receiver::<KIND>(ctx, this)?;
    let item = arg(ctx, args, 0)?;
    let to = extract::<KIND>(ctx, item, None)?;
    let to = checked(ctx, to)?;
    if from.calendar() != to.calendar() {
        return Err(ctx.throw_range_error("Temporal calendars must match"));
    }
    let opts = options(ctx, args.get(1))?;
    let largest = unit_option(ctx, opts, "largestUnit", true)?;
    let increment = increment(ctx, opts)?;
    let mode = rounding_mode(ctx, opts, Mode::Trunc)?;
    let smallest = unit_option(ctx, opts, "smallestUnit", false)?.unwrap_or(if KIND == 0 {
        Unit::Day
    } else {
        Unit::Nanosecond
    });
    let largest = largest.unwrap_or(if KIND == 1 { Unit::Hour } else { Unit::Day }.min(smallest));
    if largest > smallest
        || KIND == 0 && smallest > Unit::Day
        || KIND == 1 && largest < Unit::Hour
        || smallest > Unit::Day && !smallest.valid_increment(increment, false)
    {
        return Err(range(ctx));
    }
    let result = if largest < Unit::Day {
        let start = DateTime {
            date: from.date(),
            time: from.time(),
        };
        let end = DateTime {
            date: to.date(),
            time: to.time(),
        };
        duration::date_difference(
            ctx,
            start,
            end,
            largest,
            smallest,
            increment,
            if SINCE { mode.negated() } else { mode },
        )?
    } else {
        let nanos = mode
            .negate_if(SINCE)
            .round(
                to.nanos() - from.nanos(),
                smallest.nanos().unwrap() * increment,
            )
            .ok_or_else(|| range(ctx))?;
        Duration::from_time(nanos, largest)
    };
    duration::make_duration(ctx, None, if SINCE { result.negated() } else { result })
}

fn round_time<'s, const DATETIME: bool>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    let value = if DATETIME {
        receiver::<2>(ctx, this)?
    } else {
        receiver::<1>(ctx, this)?
    };
    let option = arg(ctx, args, 0)?;
    if ctx.get(option) == Value::UNDEFINED {
        return Err(ctx.throw_type_error("Temporal round requires options"));
    }
    let (smallest, inc, mode) = if let Some(id) = string_id(ctx.get(option)) {
        (unit(ctx, id), 1, Mode::HalfExpand)
    } else {
        let opts = options(ctx, Some(option))?;
        let inc = increment(ctx, opts)?;
        let mode = rounding_mode(ctx, opts, Mode::HalfExpand)?;
        (unit_option(ctx, opts, "smallestUnit", false)?, inc, mode)
    };
    let smallest = smallest.ok_or_else(|| ctx.throw_range_error("smallestUnit is required"))?;
    if smallest < if DATETIME { Unit::Day } else { Unit::Hour }
        || !smallest.valid_increment(inc, false)
    {
        return Err(range(ctx));
    }
    let rounded = mode
        .round(i128::from(value.time().0), smallest.nanos().unwrap() * inc)
        .ok_or_else(|| range(ctx))?;
    round_result(ctx, value, rounded)?.make(ctx)
}

fn round_result(ctx: &mut ExecCtx<'_, '_>, value: Civil, rounded: i128) -> JsResult<Civil> {
    let time = Time(rounded.rem_euclid(DAY) as i64);
    Ok(match value {
        Civil::DateTime(dt) => {
            let date = Date::from_days(dt.date.days() + rounded.div_euclid(DAY) as i64)
                .ok_or_else(|| range(ctx))?
                .with_calendar(dt.date.calendar);
            checked(ctx, Civil::DateTime(DateTime { date, time }))?
        }
        Civil::Time(_) => Civil::Time(time),
        _ => value,
    })
}

fn to_string<'s, const KIND: u8, const OPTIONS: bool>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    let value = receiver::<KIND>(ctx, this)?;
    let opts = options(ctx, if OPTIONS { args.get(0) } else { None })?;
    let cal = if KIND != 1 {
        CalendarName::read(ctx, opts)?
    } else {
        CalendarName::Never
    };
    let mut text = Text::new();
    if KIND == 0 {
        format_date(&mut text, value.date());
    } else {
        let digits = fractional_digits(ctx, opts)?;
        let mode = rounding_mode(ctx, opts, Mode::Trunc)?;
        let small = unit_option(ctx, opts, "smallestUnit", false)?;
        if small.is_some_and(|u| u < Unit::Minute) {
            return Err(range(ctx));
        }
        let precision = Precision::from_options(small, digits);
        let rounded = mode
            .round(i128::from(value.time().0), precision.increment())
            .ok_or_else(|| range(ctx))?;
        let value = round_result(ctx, value, rounded)?;
        if KIND == 2 {
            format_date(&mut text, value.date());
            text.push(format_args!("T"));
        }
        format_time(&mut text, value.time(), precision);
    }
    cal.write(&mut text, value.calendar());
    text.finish(ctx)
}

pub(super) fn format_date(text: &mut Text, date: Date) {
    let Date {
        year, month, day, ..
    } = date;
    format_year(text, year);
    text.push(format_args!("-{month:02}-{day:02}"));
}

pub(super) fn format_year(text: &mut Text, year: i32) {
    if (0..=9999).contains(&year) {
        text.push(format_args!("{year:04}"));
    } else {
        text.push(format_args!("{year:+07}"));
    }
}

pub(super) fn format_time(text: &mut Text, time: Time, precision: Precision) {
    let (h, m, s) = (
        time.field(Unit::Hour),
        time.field(Unit::Minute),
        time.field(Unit::Second),
    );
    text.push(format_args!("{h:02}:{m:02}"));
    if !matches!(precision, Precision::Minute) {
        text.push(format_args!(":{s:02}"));
        text.fraction(i128::from(time.0) % SECOND, precision);
    }
}
