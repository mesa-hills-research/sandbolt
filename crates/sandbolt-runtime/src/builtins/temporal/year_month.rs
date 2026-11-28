use super::duration::{self, Duration};
use super::iso::{Date, DateTime, Time};
use super::partial_date::{self, extract, make, receiver};
use super::*;

pub(in crate::builtins) static YEAR_MONTH: [Native; 22] = [
    Native::constructor("PlainYearMonth", 2, partial_date::construct::<true>),
    Native::getter("calendarId", partial_date::get_field::<true, 0>),
    Native::getter("era", partial_date::get_field::<true, 1>),
    Native::getter("eraYear", partial_date::get_field::<true, 15>),
    Native::getter("year", partial_date::get_field::<true, 2>),
    Native::getter("month", partial_date::get_field::<true, 3>),
    Native::getter("monthCode", partial_date::get_field::<true, 4>),
    Native::getter("daysInMonth", partial_date::get_field::<true, 11>),
    Native::getter("daysInYear", partial_date::get_field::<true, 12>),
    Native::getter("monthsInYear", partial_date::get_field::<true, 13>),
    Native::getter("inLeapYear", partial_date::get_field::<true, 14>),
    Native::method("with", 1, partial_date::with::<true>),
    Native::method("add", 1, add::<false>),
    Native::method("subtract", 1, add::<true>),
    Native::method("until", 1, difference::<false>),
    Native::method("since", 1, difference::<true>),
    Native::method("equals", 1, partial_date::equals::<true>),
    Native::method("toString", 0, partial_date::to_string::<true, true>),
    #[cfg(not(feature = "intl-datetime"))]
    Native::method("toLocaleString", 0, partial_date::to_string::<true, false>),
    #[cfg(feature = "intl-datetime")]
    Native::method(
        "toLocaleString",
        0,
        locale_string::<{ LocaleKind::YearMonth as u8 }>,
    ),
    Native::method("toJSON", 0, partial_date::to_string::<true, false>),
    Native::method("valueOf", 0, value_of),
    Native::method("toPlainDate", 1, partial_date::to_plain_date::<true>),
];

pub(in crate::builtins) static YEAR_MONTH_STATICS: [Native; 2] = [
    Native::method("from", 1, partial_date::from::<true>),
    Native::method("compare", 2, compare),
];

pub(super) fn install<'s>(ctx: &mut ExecCtx<'_, 's>, namespace: Handle<'s>) -> JsResult<()> {
    install_class(
        ctx,
        namespace,
        family::PLAIN_YEAR_MONTH,
        family::PLAIN_YEAR_MONTH_PROTO,
        "Temporal.PlainYearMonth",
        &YEAR_MONTH,
        &YEAR_MONTH_STATICS,
    )
}

fn compare<'s>(ctx: &mut ExecCtx<'_, 's>, _: Handle<'s>, args: Args<'s>) -> JsResult<Value> {
    let one = arg(ctx, args, 0)?;
    let one = extract::<true>(ctx, one, None)?;
    let two = arg(ctx, args, 1)?;
    let two = extract::<true>(ctx, two, None)?;
    Ok(order(one.days().cmp(&two.days())))
}

fn first_of_month(ctx: &mut ExecCtx<'_, '_>, date: Date) -> JsResult<Date> {
    let date = date.first_of_month();
    if date.in_range() {
        Ok(date)
    } else {
        Err(range(ctx))
    }
}

fn add<'s, const SUBTRACT: bool>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    let date = receiver::<true>(ctx, this)?;
    let item = arg(ctx, args, 0)?;
    let mut delta = duration::extract(ctx, item)?;
    if SUBTRACT {
        delta = delta.negated();
    }
    let constrain = overflow(ctx, args.get(1))?;
    let [years, months, ..] = delta.0;
    if delta.0[2..].iter().any(|&field| field != 0) {
        return Err(range(ctx));
    }
    let date = first_of_month(ctx, date)?
        .add(years, months, 0, 0, constrain)
        .filter(|date| date.in_range())
        .ok_or_else(|| range(ctx))?;
    make::<true>(ctx, None, date.first_of_month())
}

fn difference<'s, const SINCE: bool>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    let from = receiver::<true>(ctx, this)?;
    let other = arg(ctx, args, 0)?;
    let to = extract::<true>(ctx, other, None)?;
    if from.calendar != to.calendar {
        return Err(ctx.throw_range_error("Temporal calendars must match"));
    }
    let opts = options(ctx, args.get(1))?;
    let largest = unit_option(ctx, opts, "largestUnit", true)?.unwrap_or(Unit::Year);
    let increment = increment(ctx, opts)?;
    let mode = rounding_mode(ctx, opts, Mode::Trunc)?;
    let smallest = unit_option(ctx, opts, "smallestUnit", false)?.unwrap_or(Unit::Month);
    if largest > smallest || smallest > Unit::Month {
        return Err(range(ctx));
    }
    if from == to {
        return duration::make_duration(ctx, None, Duration([0; 10]));
    }
    let start = DateTime {
        date: first_of_month(ctx, from)?,
        time: Time(0),
    };
    let end = DateTime {
        date: first_of_month(ctx, to)?,
        time: Time(0),
    };
    let result = if smallest == Unit::Month && increment == 1 {
        duration::difference_unrounded(start, end, largest, false)
    } else {
        duration::date_difference(
            ctx,
            start,
            end,
            largest,
            smallest,
            increment,
            mode.negate_if(SINCE),
        )?
    };
    duration::make_duration(ctx, None, if SINCE { result.negated() } else { result })
}
