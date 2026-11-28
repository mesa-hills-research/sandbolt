use super::civil::Fields;
use super::iso::Date;
use super::month_day::REFERENCE_YEAR;
use super::*;

pub(super) fn canonical<const YEAR_MONTH: bool>(date: Date) -> Date {
    if YEAR_MONTH {
        Date { day: 1, ..date }
    } else {
        Date {
            year: REFERENCE_YEAR,
            ..date
        }
    }
}

fn checked<const YEAR_MONTH: bool>(ctx: &mut ExecCtx<'_, '_>, date: Date) -> JsResult<Date> {
    let valid = if YEAR_MONTH {
        let first = Date { day: 1, ..date }.days();
        let last = first + i64::from(iso::month_days(date.year, date.month)) - 1;
        first <= iso::DATE_MAX && last >= iso::DATE_MIN
    } else {
        date.in_range()
    };
    if valid { Ok(date) } else { Err(range(ctx)) }
}

pub(super) fn make<const YEAR_MONTH: bool>(
    ctx: &mut ExecCtx<'_, '_>,
    target: Option<ObjId>,
    date: Date,
) -> JsResult<Value> {
    let date = checked::<YEAR_MONTH>(ctx, date)?;
    if YEAR_MONTH {
        super::make(
            ctx,
            target,
            family::PLAIN_YEAR_MONTH_PROTO,
            PlainYearMonthData(date),
            ObjectData::PlainYearMonth,
        )
    } else {
        super::make(
            ctx,
            target,
            family::PLAIN_MONTH_DAY_PROTO,
            PlainMonthDayData(date),
            ObjectData::PlainMonthDay,
        )
    }
}

fn slot<'s, const YEAR_MONTH: bool>(ctx: &ExecCtx<'_, 's>, item: Handle<'s>) -> Option<Date> {
    match (YEAR_MONTH, object_data(ctx, item)) {
        (true, Some(ObjectData::PlainYearMonth(value))) => Some(value.0),
        (false, Some(ObjectData::PlainMonthDay(value))) => Some(value.0),
        _ => None,
    }
}

pub(super) fn receiver<'s, const YEAR_MONTH: bool>(
    ctx: &mut ExecCtx<'_, 's>,
    item: Handle<'s>,
) -> JsResult<Date> {
    slot::<YEAR_MONTH>(ctx, item).ok_or_else(|| incompatible(ctx))
}

pub(super) fn construct<'s, const YEAR_MONTH: bool>(
    ctx: &mut ExecCtx<'_, 's>,
    _: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    let target = civil::new_target(ctx)?;
    let first = integer_arg(ctx, args, 0)?;
    let second = integer_arg(ctx, args, 1)?;
    civil::ctor_calendar(ctx, args.get(2))?;
    let reference = if let Some(reference) = args.get(3).filter(|&v| ctx.get(v) != Value::UNDEFINED)
    {
        integer(ctx, reference)?
    } else if YEAR_MONTH {
        1
    } else {
        i64::from(REFERENCE_YEAR)
    };
    let (year, month, day) = if YEAR_MONTH {
        (first, second, reference)
    } else {
        (reference, first, second)
    };
    let date = Date::new(year, month, day, false).ok_or_else(|| range(ctx))?;
    make::<YEAR_MONTH>(ctx, Some(target), date)
}

pub(super) fn get_field<'s, const YEAR_MONTH: bool, const FIELD: u8>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    _: Args<'s>,
) -> JsResult<Value> {
    let date = receiver::<YEAR_MONTH>(ctx, this)?;
    civil::date_field::<FIELD>(ctx, date)
}

fn read_fields<'s, const YEAR_MONTH: bool>(
    ctx: &mut ExecCtx<'_, 's>,
    item: Handle<'s>,
) -> JsResult<Fields> {
    Fields::read_names(
        ctx,
        item,
        if YEAR_MONTH {
            Fields::YEAR_MONTH
        } else {
            Fields::DATE
        },
    )
}

fn resolve_fields<const YEAR_MONTH: bool>(
    ctx: &mut ExecCtx<'_, '_>,
    mut fields: Fields,
    constrain: bool,
    base: Option<Date>,
) -> JsResult<Date> {
    if YEAR_MONTH {
        fields.day = Some(1);
    } else {
        // Only the leap-year cycle matters when regulating the day.
        fields.year = Some(
            fields
                .year
                .map_or(f64::from(REFERENCE_YEAR), |year| year % 400.0),
        );
    }
    let date = fields.date(ctx, constrain, base)?;
    checked::<YEAR_MONTH>(ctx, canonical::<YEAR_MONTH>(date))
}

pub(super) fn extract<'s, const YEAR_MONTH: bool>(
    ctx: &mut ExecCtx<'_, 's>,
    item: Handle<'s>,
    opts: Option<Handle<'s>>,
) -> JsResult<Date> {
    if let Some(date) = slot::<YEAR_MONTH>(ctx, item) {
        overflow(ctx, opts)?;
        return Ok(date);
    }
    if ctx.get(item).as_object().is_some() {
        calendar_from_fields(ctx, item)?;
        let fields = read_fields::<YEAR_MONTH>(ctx, item)?;
        let constrain = overflow(ctx, opts)?;
        return resolve_fields::<YEAR_MONTH>(ctx, fields, constrain, None);
    }
    let Some(id) = string_id(ctx.get(item)) else {
        return Err(ctx.throw_type_error("Expected a Temporal string or object"));
    };
    let goal = if YEAR_MONTH {
        parse::Goal::YearMonth
    } else {
        parse::Goal::MonthDay
    };
    let parsed =
        parse::read(ctx, id, |input| parse::iso(goal, input))?.ok_or_else(|| range(ctx))?;
    if parsed.offset == Some(parse::Offset::Z)
        || parsed
            .calendar
            .is_some_and(|span| !calendar_is_iso(ctx, id, span))
    {
        return Err(range(ctx));
    }
    overflow(ctx, opts)?;
    checked::<YEAR_MONTH>(ctx, canonical::<YEAR_MONTH>(parsed.date.unwrap()))
}

pub(super) fn from<'s, const YEAR_MONTH: bool>(
    ctx: &mut ExecCtx<'_, 's>,
    _: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    let item = arg(ctx, args, 0)?;
    let date = extract::<YEAR_MONTH>(ctx, item, args.get(1))?;
    make::<YEAR_MONTH>(ctx, None, date)
}

pub(super) fn with<'s, const YEAR_MONTH: bool>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    let date = receiver::<YEAR_MONTH>(ctx, this)?;
    let item = arg(ctx, args, 0)?;
    civil::reject_calendar_or_zone(ctx, item)?;
    let fields = read_fields::<YEAR_MONTH>(ctx, item)?;
    if fields.is_empty() {
        return Err(ctx.throw_type_error("No partial Temporal fields"));
    }
    let constrain = overflow(ctx, args.get(1))?;
    let date = resolve_fields::<YEAR_MONTH>(ctx, fields, constrain, Some(date))?;
    make::<YEAR_MONTH>(ctx, None, date)
}

pub(super) fn equals<'s, const YEAR_MONTH: bool>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    let one = receiver::<YEAR_MONTH>(ctx, this)?;
    let other = arg(ctx, args, 0)?;
    let two = extract::<YEAR_MONTH>(ctx, other, None)?;
    Ok(Value::bool(one == two))
}

pub(super) fn to_plain_date<'s, const YEAR_MONTH: bool>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    let date = receiver::<YEAR_MONTH>(ctx, this)?;
    let item = arg(ctx, args, 0)?;
    if ctx.get(item).as_object().is_none() {
        return Err(ctx.throw_type_error("Expected Temporal date fields"));
    }
    let names: &[&str] = if YEAR_MONTH { &["day"] } else { &["year"] };
    let fields = Fields::read_names(ctx, item, names)?;
    if fields.is_empty() {
        return Err(ctx.throw_type_error("Missing Temporal date field"));
    }
    let date = fields.date(ctx, true, Some(date))?;
    civil::make_date(ctx, None, date)
}

pub(super) fn to_string<'s, const YEAR_MONTH: bool, const OPTIONS: bool>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    let date = receiver::<YEAR_MONTH>(ctx, this)?;
    let opts = options(ctx, if OPTIONS { args.get(0) } else { None })?;
    let suffix = string_option(
        ctx,
        opts,
        "calendarName",
        &[
            ("auto", ""),
            ("never", ""),
            ("always", "[u-ca=iso8601]"),
            ("critical", "[!u-ca=iso8601]"),
        ],
    )?
    .unwrap_or("");
    let mut text = Text::new();
    if !suffix.is_empty() {
        civil::format_date(&mut text, date);
        text.push(format_args!("{suffix}"));
    } else if YEAR_MONTH {
        civil::format_year(&mut text, date.year);
        text.push(format_args!("-{:02}", date.month));
    } else {
        text.push(format_args!("{:02}-{:02}", date.month, date.day));
    }
    text.finish(ctx)
}
