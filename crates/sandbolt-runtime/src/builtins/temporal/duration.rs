use super::iso::{Date, DateTime};
use super::round::{DAY, SECOND};
use super::zoned::Zoned;
use super::*;

const LIMIT: i128 = (1_i128 << 53) * SECOND;
const READ_ORDER: [usize; 10] = [3, 4, 8, 7, 5, 1, 9, 6, 2, 0];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Duration(pub [i128; 10]);

impl Duration {
    fn valid(self) -> bool {
        let sign = self.sign();
        self.0[..3].iter().all(|v| v.unsigned_abs() < 1 << 32)
            && self.0.iter().all(|&v| v == 0 || v.signum() == sign)
            && self.0[3..]
                .iter()
                .zip(&Unit::ALL[3..])
                .try_fold(0_i128, |sum, (&n, unit)| {
                    sum.checked_add(n.checked_mul(unit.nanos().unwrap())?)
                })
                .is_some_and(|sum| sum.unsigned_abs() < LIMIT as u128)
    }

    // Duration stores Number fields, even when balancing used exact integers.
    fn number_fields(self) -> Self {
        Self(self.0.map(|value| (value as f64) as i128))
    }

    fn sign(self) -> i128 {
        self.0
            .iter()
            .copied()
            .find(|&v| v != 0)
            .map_or(0, i128::signum)
    }
    fn largest(self) -> Unit {
        self.0
            .iter()
            .position(|&v| v != 0)
            .map_or(Unit::Nanosecond, |u| Unit::ALL[u])
    }
    pub(super) fn negated(self) -> Self {
        Self(self.0.map(|v| -v))
    }
    pub(super) fn time_nanos(self) -> i128 {
        self.fixed_nanos(Unit::Hour)
    }

    fn fixed_nanos(self, largest: Unit) -> i128 {
        self.0[largest as usize..]
            .iter()
            .zip(&Unit::ALL[largest as usize..])
            .map(|(&n, unit)| n * unit.nanos().unwrap())
            .sum()
    }

    pub(super) fn from_time(mut nanos: i128, largest: Unit) -> Self {
        let mut fields = [0; 10];
        for &unit in &Unit::ALL[largest as usize..] {
            let size = unit.nanos().unwrap();
            fields[unit as usize] = nanos / size;
            nanos %= size;
        }
        Self(fields)
    }
}

pub(in crate::builtins) static DURATION: [Native; 24] = [
    Native::constructor("Duration", 0, construct),
    Native::getter("years", field::<0>),
    Native::getter("months", field::<1>),
    Native::getter("weeks", field::<2>),
    Native::getter("days", field::<3>),
    Native::getter("hours", field::<4>),
    Native::getter("minutes", field::<5>),
    Native::getter("seconds", field::<6>),
    Native::getter("milliseconds", field::<7>),
    Native::getter("microseconds", field::<8>),
    Native::getter("nanoseconds", field::<9>),
    Native::getter("sign", sign),
    Native::getter("blank", blank),
    Native::method("with", 1, with),
    Native::method("negated", 0, transform::<false>),
    Native::method("abs", 0, transform::<true>),
    Native::method("add", 1, add::<false>),
    Native::method("subtract", 1, add::<true>),
    Native::method("round", 1, round_duration),
    Native::method("total", 1, total),
    Native::method("toString", 0, to_string::<true>),
    Native::method("toJSON", 0, to_string::<false>),
    #[cfg(not(feature = "intl-number"))]
    Native::method("toLocaleString", 0, to_string::<false>),
    #[cfg(feature = "intl-number")]
    Native::method("toLocaleString", 0, locale_string),
    Native::method("valueOf", 0, value_of),
];

pub(in crate::builtins) static DURATION_STATICS: [Native; 2] = [
    Native::method("from", 1, from),
    Native::method("compare", 2, compare),
];

pub(super) fn install<'s>(ctx: &mut ExecCtx<'_, 's>, namespace: Handle<'s>) -> JsResult<()> {
    install_class(
        ctx,
        namespace,
        family::DURATION,
        family::DURATION_PROTO,
        "Temporal.Duration",
        &DURATION,
        &DURATION_STATICS,
    )
}

pub(super) fn make_duration(
    ctx: &mut ExecCtx<'_, '_>,
    target: Option<ObjId>,
    duration: Duration,
) -> JsResult<Value> {
    let duration = duration.number_fields();
    if !duration.valid() {
        return Err(range(ctx));
    }
    make(
        ctx,
        target,
        family::DURATION_PROTO,
        DurationData(duration),
        ObjectKind::Duration,
    )
}

fn duration_integer<'s>(ctx: &mut ExecCtx<'_, 's>, value: Handle<'s>) -> JsResult<i128> {
    let number = convert::to_number(ctx, value)?;
    if !number.is_finite() || number.trunc() != number {
        return Err(range(ctx));
    }
    Ok(number as i128)
}

fn construct<'s>(ctx: &mut ExecCtx<'_, 's>, _: Handle<'s>, args: Args<'s>) -> JsResult<Value> {
    let Some(target) = ctx.new_target() else {
        return Err(ctx.throw_type_error("Temporal constructor requires new"));
    };
    let mut fields = [0; 10];
    for (i, cell) in fields.iter_mut().enumerate() {
        if let Some(value) = args.get(i).filter(|&v| ctx.get(v) != Value::UNDEFINED) {
            *cell = duration_integer(ctx, value)?;
        }
    }
    make_duration(ctx, Some(target), Duration(fields))
}

fn receiver<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>) -> JsResult<Duration> {
    if let Some(ObjectData::Duration(value)) = object_data(ctx, this) {
        Ok(value.0)
    } else {
        Err(incompatible(ctx))
    }
}

fn field<'s, const I: usize>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    _: Args<'s>,
) -> JsResult<Value> {
    Ok(Value::number(receiver(ctx, this)?.0[I] as f64))
}

fn sign<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>, _: Args<'s>) -> JsResult<Value> {
    Ok(Value::int32(receiver(ctx, this)?.sign() as i32))
}

fn blank<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>, _: Args<'s>) -> JsResult<Value> {
    Ok(Value::bool(receiver(ctx, this)?.sign() == 0))
}

fn transform<'s, const ABS: bool>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    _: Args<'s>,
) -> JsResult<Value> {
    let duration = receiver(ctx, this)?;
    let result = if ABS && duration.sign() >= 0 {
        duration
    } else {
        duration.negated()
    };
    make_duration(ctx, None, result)
}

fn read_fields<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    value: Handle<'s>,
    mut fields: Duration,
) -> JsResult<Duration> {
    if ctx.get(value).as_object().is_none() {
        return Err(ctx.throw_type_error("Expected a Temporal duration object"));
    }
    let mut any = false;
    for i in READ_ORDER {
        let item = get(ctx, value, Unit::PLURALS[i])?;
        if ctx.get(item) == Value::UNDEFINED {
            continue;
        }
        any = true;
        fields.0[i] = duration_integer(ctx, item)?;
    }
    if !any {
        return Err(ctx.throw_type_error("No Temporal duration fields"));
    }
    Ok(fields)
}

pub(super) fn extract<'s>(ctx: &mut ExecCtx<'_, 's>, value: Handle<'s>) -> JsResult<Duration> {
    if let Some(ObjectData::Duration(duration)) = object_data(ctx, value) {
        return Ok(duration.0);
    }
    let result = if let Some(id) = string_id(ctx.get(value)) {
        Duration(parse::read(ctx, id, |input| parse::duration(input))?.ok_or_else(|| range(ctx))?)
            .number_fields()
    } else {
        read_fields(ctx, value, Duration([0; 10]))?
    };
    if result.valid() {
        Ok(result)
    } else {
        Err(range(ctx))
    }
}

fn from<'s>(ctx: &mut ExecCtx<'_, 's>, _: Handle<'s>, args: Args<'s>) -> JsResult<Value> {
    let value = arg(ctx, args, 0)?;
    let duration = extract(ctx, value)?;
    make_duration(ctx, None, duration)
}

fn with<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>, args: Args<'s>) -> JsResult<Value> {
    let current = receiver(ctx, this)?;
    let item = arg(ctx, args, 0)?;
    let duration = read_fields(ctx, item, current)?;
    make_duration(ctx, None, duration)
}

fn add<'s, const SUBTRACT: bool>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    let current = receiver(ctx, this)?;
    let item = arg(ctx, args, 0)?;
    let other = extract(ctx, item)?;
    let largest = current.largest().min(other.largest());
    if largest < Unit::Day {
        return Err(range(ctx));
    }
    let left = current.fixed_nanos(Unit::Day);
    let right = other.fixed_nanos(Unit::Day);
    let total = if SUBTRACT { left - right } else { left + right };
    make_duration(ctx, None, Duration::from_time(total, largest))
}

pub(super) enum Relative {
    Plain(DateTime),
    Zoned(Zoned),
}

fn relative_to<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    options: Option<Handle<'s>>,
) -> JsResult<Option<Relative>> {
    let Some(options) = options else {
        return Ok(None);
    };
    let item = get(ctx, options, "relativeTo")?;
    if ctx.get(item) == Value::UNDEFINED {
        return Ok(None);
    }
    zoned::relative(ctx, item).map(Some)
}

fn destination(
    ctx: &mut ExecCtx<'_, '_>,
    start: DateTime,
    duration: Duration,
) -> JsResult<DateTime> {
    if duration.sign() == 0 {
        return Ok(start);
    }
    if !start.in_range() {
        return Err(range(ctx));
    }
    let [year, month, week, day, ..] = duration.0;
    let date = start
        .date
        .add(year, month, week, day, true)
        .filter(|d| d.in_range())
        .ok_or_else(|| range(ctx))?;
    let result = DateTime::from_nanos(DateTime { date, ..start }.nanos() + duration.time_nanos())
        .filter(|dt| dt.in_range())
        .ok_or_else(|| range(ctx))?;
    Ok(result)
}

fn compare<'s>(ctx: &mut ExecCtx<'_, 's>, _: Handle<'s>, args: Args<'s>) -> JsResult<Value> {
    let a = arg(ctx, args, 0)?;
    let a = extract(ctx, a)?;
    let b = arg(ctx, args, 1)?;
    let b = extract(ctx, b)?;
    let opts = options(ctx, args.get(2))?;
    let relative = relative_to(ctx, opts)?;
    if a == b {
        return Ok(Value::int32(0));
    }
    let largest = a.largest().min(b.largest());
    if largest <= Unit::Day
        && let Some(Relative::Zoned(start)) = &relative
    {
        return Ok(order(
            start.add(ctx, a, true)?.cmp(&start.add(ctx, b, true)?),
        ));
    }
    let (one, two) = if largest < Unit::Day {
        let Some(Relative::Plain(start)) = relative else {
            return Err(ctx.throw_range_error("Calendar units need relativeTo"));
        };
        let fixed = |ctx: &mut ExecCtx<'_, '_>, duration: Duration| {
            let [y, m, w, d, ..] = duration.0;
            let date = start
                .date
                .add(y, m, w, d, true)
                .filter(|d| d.in_range())
                .ok_or_else(|| range(ctx))?;
            let nanos = i128::from(date.days() - start.date.days()) * DAY + duration.time_nanos();
            if nanos.abs() >= LIMIT {
                return Err(range(ctx));
            }
            Ok(nanos)
        };
        (fixed(ctx, a)?, fixed(ctx, b)?)
    } else {
        (a.fixed_nanos(Unit::Day), b.fixed_nanos(Unit::Day))
    };
    Ok(order(one.cmp(&two)))
}

fn round_duration<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    let duration = receiver(ctx, this)?;
    let value = arg(ctx, args, 0)?;
    if ctx.get(value) == Value::UNDEFINED {
        return Err(ctx.throw_type_error("Duration.round requires options"));
    }
    let (largest, smallest, inc, mode, relative) = if let Some(id) = string_id(ctx.get(value)) {
        let smallest = unit(ctx, id).ok_or_else(|| range(ctx))?;
        (None, Some(smallest), 1, Mode::HalfExpand, None)
    } else {
        let opts = options(ctx, Some(value))?;
        let largest_name = option_string(ctx, opts, "largestUnit")?;
        let largest = read_unit(ctx, largest_name, true)?;
        let relative = relative_to(ctx, opts)?;
        let inc = increment(ctx, opts)?;
        let mode = rounding_mode(ctx, opts, Mode::HalfExpand)?;
        let smallest = unit_option(ctx, opts, "smallestUnit", false)?;
        if largest_name.is_none() && smallest.is_none() {
            return Err(range(ctx));
        }
        (largest, smallest, inc, mode, relative)
    };
    let smallest = smallest.unwrap_or(Unit::Nanosecond);
    let largest = largest.unwrap_or(duration.largest().min(smallest));
    if largest > smallest
        || smallest > Unit::Day && !smallest.valid_increment(inc, false)
        || smallest <= Unit::Day && inc > 1 && largest != smallest
    {
        return Err(range(ctx));
    }
    let result = match relative {
        Some(Relative::Zoned(start)) => {
            let end = start.add(ctx, duration, true)?;
            zoned::difference_relative(ctx, &start, end, largest, smallest, inc, mode)?
        }
        Some(Relative::Plain(start)) => {
            let end = destination(ctx, start, duration)?;
            date_difference(ctx, start, end, largest, smallest, inc, mode)?
        }
        None if duration.largest() >= Unit::Day && largest >= Unit::Day => {
            let quantum = smallest.nanos().unwrap() * inc;
            let rounded = mode.round(duration.fixed_nanos(Unit::Day), quantum);
            Duration::from_time(rounded.ok_or_else(|| range(ctx))?, largest)
        }
        None => return Err(ctx.throw_range_error("Calendar units need relativeTo")),
    };
    make_duration(ctx, None, result)
}

fn total<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>, args: Args<'s>) -> JsResult<Value> {
    let duration = receiver(ctx, this)?;
    let value = arg(ctx, args, 0)?;
    if ctx.get(value) == Value::UNDEFINED {
        return Err(ctx.throw_type_error("Duration.total requires options"));
    }
    let (relative, unit) = if let Some(id) = string_id(ctx.get(value)) {
        (None, unit(ctx, id).ok_or_else(|| range(ctx))?)
    } else {
        let opts = options(ctx, Some(value))?;
        let relative = relative_to(ctx, opts)?;
        let unit = unit_option(ctx, opts, "unit", false)?
            .ok_or_else(|| ctx.throw_range_error("unit is required"))?;
        (relative, unit)
    };
    if let Some(Relative::Zoned(start)) = &relative {
        let end = start.add(ctx, duration, true)?;
        return Ok(Value::number(zoned::total_relative(ctx, start, end, unit)?));
    }
    let (numerator, denominator) = if let Some(Relative::Plain(start)) = relative {
        let end = destination(ctx, start, duration)?;
        if let Some(scale) = unit.nanos() {
            (end.nanos() - start.nanos(), scale)
        } else {
            let (whole, nearer, farther) = calendar_window(ctx, start, end, unit, unit, 1, false)?;
            let Some((farther, step)) = farther else {
                return Ok(Value::number(whole.0[unit as usize] as f64));
            };
            let span = (farther - nearer).abs();
            (
                whole.0[unit as usize] * span + (end.nanos() - nearer).abs() * step,
                span,
            )
        }
    } else {
        let scale = unit
            .nanos()
            .filter(|_| duration.largest() >= Unit::Day)
            .ok_or_else(|| ctx.throw_range_error("Calendar units need relativeTo"))?;
        (duration.fixed_nanos(Unit::Day), scale)
    };
    let total = ratio(numerator, denominator).ok_or_else(|| range(ctx))?;
    Ok(Value::number(total))
}

// Scale to a 53-bit significand and round the integer ratio once. None when the denominator
// isn't positive, such as the length of a window whose ends meet.
pub(super) fn ratio(num: i128, den: i128) -> Option<f64> {
    if den <= 0 {
        return None;
    }
    if num == 0 {
        return Some(0.0);
    }
    let n = num.abs();
    let mut exponent = den.leading_zeros() as i32 - n.leading_zeros() as i32;
    if if exponent >= 0 {
        n < den << exponent
    } else {
        n << -exponent < den
    } {
        exponent -= 1;
    }
    let shift = 52 - exponent;
    let (n, d) = if shift >= 0 {
        (n << shift, den)
    } else {
        (n, den << -shift)
    };
    let q = n / d;
    let rem = n % d;
    let extra = rem > d - rem || rem == d - rem && q % 2 != 0;
    Some(((q + i128::from(extra)) as f64) * 2_f64.powi(-shift) * (num.signum() as f64))
}

#[cfg(feature = "intl-number")]
fn locale_string<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    let duration = receiver(ctx, this)?;
    crate::builtins::intl::duration::locale_string(ctx, args, duration.0)
}

fn to_string<'s, const OPTIONS: bool>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    let duration = receiver(ctx, this)?;
    let opts = options(ctx, if OPTIONS { args.get(0) } else { None })?;
    let digits = fractional_digits(ctx, opts)?;
    let mode = rounding_mode(ctx, opts, Mode::Trunc)?;
    let smallest = unit_option(ctx, opts, "smallestUnit", false)?;
    if smallest.is_some_and(|u| u < Unit::Second) {
        return Err(range(ctx));
    }
    let precision = Precision::from_options(smallest, digits);
    let increment = precision.increment();
    let duration = if increment > 1 {
        let rounded = mode
            .round(duration.fixed_nanos(Unit::Day), increment)
            .ok_or_else(|| range(ctx))?;
        if rounded.abs() >= LIMIT {
            return Err(range(ctx));
        }
        let mut balanced =
            Duration::from_time(rounded, duration.largest().clamp(Unit::Day, Unit::Second));
        balanced.0[..3].copy_from_slice(&duration.0[..3]);
        balanced
    } else {
        duration
    };
    let seconds_ns = duration.fixed_nanos(Unit::Second);
    let Duration([year, month, week, day, hour, minute, ..]) = duration;
    let mut text = Text::new();
    if duration.sign() < 0 {
        text.push(format_args!("-"));
    }
    text.push(format_args!("P"));
    for (value, suffix) in [(year, 'Y'), (month, 'M'), (week, 'W'), (day, 'D')] {
        if value != 0 {
            text.push(format_args!("{}{suffix}", value.abs()));
        }
    }
    let show_seconds = seconds_ns != 0
        || !matches!(precision, Precision::Auto)
        || [year, month, week, day, hour, minute] == [0; 6];
    if hour != 0 || minute != 0 || show_seconds {
        text.push(format_args!("T"));
        if hour != 0 {
            text.push(format_args!("{}H", hour.abs()));
        }
        if minute != 0 {
            text.push(format_args!("{}M", minute.abs()));
        }
        if show_seconds {
            let seconds_ns = seconds_ns.abs();
            text.push(format_args!("{}", seconds_ns / SECOND));
            text.fraction(seconds_ns % SECOND, precision);
            text.push(format_args!("S"));
        }
    }
    text.finish(ctx)
}

fn anchor(start: DateTime, fields: Duration) -> Option<DateTime> {
    let [year, month, week, day, ..] = fields.0;
    let date = start.date.add(year, month, week, day, true)?;
    Some(DateTime { date, ..start })
}

#[cfg(feature = "intl-calendars")]
fn calendar_anchor(
    start: DateTime,
    end: DateTime,
    largest: Unit,
    fields: &mut Duration,
) -> DateTime {
    let cal = start.date.calendar;
    let start_fields = cal.fields(start.date.days());
    let end_fields = cal.fields(end.date.days());
    let direction = (end.nanos() - start.nanos()).signum();
    let end_position = (end_fields.year, end_fields.month, end_fields.day, end.time);
    let move_position = |year: i32, month: u8| (year, month, start_fields.day, start.time);
    let mut cursor = start;
    if largest == Unit::Year {
        fields.0[0] = i128::from(end_fields.year - start_fields.year);
        cursor = anchor(start, *fields).unwrap();
        let candidate = cal.fields(cursor.date.days());
        let raw = (
            candidate.year,
            start_fields.month_code,
            start_fields.day,
            start.time,
        );
        let end_code = (
            end_fields.year,
            end_fields.month_code,
            end_fields.day,
            end.time,
        );
        if raw.cmp(&end_code) as i128 == direction
            || move_position(candidate.year, candidate.month).cmp(&end_position) as i128
                == direction
        {
            fields.0[0] -= direction;
            cursor = anchor(start, *fields).unwrap();
        }
    }
    let after_years = cal.fields(cursor.date.days());
    let months = cal.month_index(end_fields.year, end_fields.month)
        - cal.month_index(after_years.year, after_years.month);
    fields.0[1] = i128::from(months);
    // Count whole months before constraining the last day to a shorter month.
    if months != 0
        && move_position(end_fields.year, end_fields.month).cmp(&end_position) as i128 == direction
    {
        fields.0[1] -= direction;
    }
    anchor(start, *fields).unwrap()
}

pub(super) fn difference_unrounded(
    start: DateTime,
    end: DateTime,
    largest: Unit,
    weeks: bool,
) -> Duration {
    let direction = (end.nanos() - start.nanos()).signum();
    let mut fields = Duration([0; 10]);
    let mut cursor = start;
    if largest <= Unit::Month && direction != 0 {
        #[cfg(feature = "intl-calendars")]
        if start.date.calendar != Calendar::Iso {
            cursor = calendar_anchor(start, end, largest, &mut fields);
        }
        if start.date.calendar == Calendar::Iso {
            let Date {
                year: y1,
                month: m1,
                ..
            } = start.date;
            let Date {
                year: y2,
                month: m2,
                ..
            } = end.date;
            let mut months = i128::from(y2 - y1) * 12 + i128::from(m2) - i128::from(m1);
            fields.0[1] = months;
            cursor = anchor(start, fields).unwrap();
            if (cursor.nanos() - end.nanos()).signum() == direction {
                months -= direction;
                fields.0[1] = months;
                cursor = anchor(start, fields).unwrap();
            }
            if largest == Unit::Year {
                fields.0[0] = months / 12;
                fields.0[1] = months % 12;
            }
        }
    }
    let mut delta = end.nanos() - cursor.nanos();
    if weeks {
        fields.0[2] = delta / (7 * DAY);
        delta %= 7 * DAY;
    }
    let fixed = Duration::from_time(delta, largest.max(Unit::Day));
    fields.0[3..].copy_from_slice(&fixed.0[3..]);
    fields
}

type CalendarWindow = (Duration, i128, Option<(i128, i128)>);

fn calendar_window(
    ctx: &mut ExecCtx<'_, '_>,
    start: DateTime,
    end: DateTime,
    largest: Unit,
    smallest: Unit,
    increment: i128,
    check_exact: bool,
) -> JsResult<CalendarWindow> {
    let mut low = difference_unrounded(
        start,
        end,
        largest,
        smallest == Unit::Week || largest == Unit::Week,
    );
    low.0[smallest as usize + 1..].fill(0);
    low.0[smallest as usize] = low.0[smallest as usize] / increment * increment;
    let nearer = anchor(start, low).ok_or_else(|| range(ctx))?.nanos();
    let sign = (end.nanos() - nearer).signum();
    let sign = if sign == 0 && check_exact {
        // Calendar rounding validates both ends even when the nearer end is exact.
        (end.nanos() - start.nanos()).signum()
    } else {
        sign
    };
    if sign == 0 {
        return Ok((low, nearer, None));
    }
    let mut high = low;
    high.0[smallest as usize] += sign * increment;
    let farther = anchor(start, high)
        .filter(|dt| smallest == Unit::Day || dt.date.in_range())
        .ok_or_else(|| range(ctx))?
        .nanos();
    Ok((low, nearer, Some((farther, sign))))
}

pub(super) fn date_difference(
    ctx: &mut ExecCtx<'_, '_>,
    start: DateTime,
    end: DateTime,
    largest: Unit,
    smallest: Unit,
    increment: i128,
    mode: Mode,
) -> JsResult<Duration> {
    if largest >= Unit::Day {
        let quantum = smallest.nanos().unwrap() * increment;
        let rounded = mode.round(end.nanos() - start.nanos(), quantum);
        return Ok(Duration::from_time(
            rounded.ok_or_else(|| range(ctx))?,
            largest,
        ));
    }
    if smallest <= Unit::Day {
        let (mut low, nearer, farther) = calendar_window(
            ctx,
            start,
            end,
            largest,
            smallest,
            increment,
            smallest != Unit::Day,
        )?;
        if let Some((farther, sign)) = farther {
            let width = (farther - nearer).abs();
            let index = low.0[smallest as usize] / increment;
            let scaled = index * width + end.nanos() - nearer;
            let rounded_index = mode.round(scaled, width).ok_or_else(|| range(ctx))? / width;
            if rounded_index != index {
                if smallest != largest {
                    let target = DateTime::from_nanos(farther).ok_or_else(|| range(ctx))?;
                    return Ok(difference_unrounded(
                        start,
                        target,
                        largest,
                        smallest == Unit::Week || largest == Unit::Week,
                    ));
                }
                low.0[smallest as usize] += sign * increment;
            }
        }
        return Ok(low);
    }
    let mut raw = difference_unrounded(start, end, largest, largest == Unit::Week);
    let anchor = anchor(start, raw).ok_or_else(|| range(ctx))?;
    let rounded = mode
        .round(
            end.nanos() - anchor.nanos(),
            smallest.nanos().unwrap() * increment,
        )
        .ok_or_else(|| range(ctx))?;
    let fixed = Duration::from_time(rounded, Unit::Hour);
    if rounded.abs() >= DAY {
        let target = DateTime::from_nanos(anchor.nanos() + rounded).ok_or_else(|| range(ctx))?;
        return Ok(difference_unrounded(
            start,
            target,
            largest,
            largest == Unit::Week,
        ));
    }
    raw.0[4..].copy_from_slice(&fixed.0[4..]);
    Ok(raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integer_duration_validation_checks_the_normalized_limit() {
        assert!(
            Duration([
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                4_503_599_627_370_497_024,
                4_503_599_627_370_494_951_424,
                0
            ])
            .valid()
        );
        assert!(!Duration([0, 0, 0, 0, 0, 0, 1 << 53, 0, 0, 0]).valid());
        assert!(!Duration([0, 0, 0, 0, 0, 0, 0, 0, 0, i128::MAX]).valid());
        assert!(!Duration([0, 0, 0, 0, 0, 0, 1, -1, 0, 0]).valid());
    }

    #[test]
    fn a_ratio_rounds_even_at_a_tie() {
        let round_down = ratio((1_i128 << 54) + 2, 2);
        let round_up = ratio((1_i128 << 54) + 6, 2);
        assert_eq!(round_down, Some((1_u64 << 53) as f64));
        assert_eq!(round_up, Some(((1_u64 << 53) + 4) as f64));
        assert_eq!(ratio(-1, 3), Some(-1.0 / 3.0));
    }

    #[test]
    fn a_ratio_over_an_empty_or_negative_denominator_is_none() {
        assert_eq!(ratio(5, 0), None);
        assert_eq!(ratio(0, 0), None);
        assert_eq!(ratio(-5, 0), None);
        assert_eq!(ratio(5, -3), None);
    }
}
