use sandbolt_intl::calendar::Calendar;
use sandbolt_intl::datetime::{
    Components, DateFields, DateLocale, Field, Format, FormatOptions, HourCycle, Source,
    SpecificZoneName, Style, Width, ZoneFields,
};
use sandbolt_intl::{NumberLocale, NumberingSystem};

use crate::builtins::{core, make_native_fn, num_date::date, set_fn_metadata, temporal, time_zone};
use crate::gc::{Trace, Tracer};
use temporal::{LocaleInput, LocaleKind};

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
    zone_region: [u8; 3],
    explicit_zone: bool,
    options: FormatOptions,
}

impl State {
    fn zone_region(&self) -> &str {
        std::str::from_utf8(&self.zone_region)
            .unwrap()
            .trim_end_matches('\0')
    }

    fn zone_id(&self) -> time_zone::ZoneId {
        if self.explicit_zone {
            self.zone.id()
        } else {
            self.zone.primary_id()
        }
    }
}

fn pack_zone_region(region: &str) -> [u8; 3] {
    let mut code = [0; 3];
    code[..region.len()].copy_from_slice(region.as_bytes());
    code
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
    let state = create(ctx, args, Required::Any, Defaults::Date, None)?;
    let id = ctx.object_id(object)?;
    ctx.allocate(|rt| {
        let data = TrackedBox::new(
            &rt.heap.ledger,
            DateTimeFormatData {
                state: state.clone(),
                bound: None,
            },
        )?;
        let kind = ObjectKind::DateTimeFormat(data);
        rt.heap
            .objects
            .write(id)
            .unwrap()
            .set_kind(&rt.heap.ledger, kind)
    })?;
    if target.is_none() && legacy_instance(ctx, this)? {
        return define_legacy_fallback(
            ctx,
            this,
            object,
            "Cannot initialize legacy Intl.DateTimeFormat",
        );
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
    zone_override: Option<time_zone::TimeZone>,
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
    let mut host_region = None;
    if matched.is_none() {
        let platform = ctx.runtime.locale.is_none().then(platform_locale).flatten();
        let host = ctx
            .runtime
            .locale
            .as_ref()
            .map(|host| &*host.0)
            .or(platform.as_ref());
        // A host locale supplies its region but not its extensions.
        if let Some(host) = host
            && let Some(found) = DateLocale::lookup(host)
        {
            matched = Some(found);
            host_region = host.region().map(pack_zone_region);
        }
    }
    let locale = matched.unwrap_or_else(DateLocale::fallback);
    let mut tag = Locale::parse(locale.name()).expect("CLDR date locale");
    let mut requested = requested.unwrap_or_else(|| tag.clone());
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
    let (zone, explicit_zone) = if let Some(zone) = zone_override {
        if option(ctx, opts, "timeZone")?.is_some() {
            return Err(ctx.throw_type_error("A ZonedDateTime supplies its own time zone"));
        }
        (zone, false)
    } else if let Some(zone) = option_text(ctx, opts, "timeZone")? {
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
    let explicit = request;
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
    let options = FormatOptions {
        locale,
        calendar,
        digits,
        decimal: number_locale.decimal_separator(digits),
        cycle,
        request: explicit,
        date_style,
        time_style,
        basic,
    };
    let format = Format::new(FormatOptions { request, ..options }, || {
        ctx.tick_interrupt(1)
    })?;
    // The requested region can differ from the locale that supplies the text.
    let zone_region = host_region.unwrap_or_else(|| {
        if requested.region().is_none() && format.uses_generic_zone() {
            requested.maximize();
        }
        pack_zone_region(requested.region().unwrap_or("001"))
    });
    let tag = ctx.new_string(&tag.to_string())?;
    let ValueKind::String(tag) = ctx.get(tag).decode() else {
        unreachable!()
    };
    Ok(State {
        format,
        tag,
        zone,
        zone_region,
        explicit_zone,
        options,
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
    if state.options.date_style.is_some() || state.options.time_style.is_some() {
        for (key, value) in [
            ("dateStyle", state.options.date_style),
            ("timeStyle", state.options.time_style),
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

enum Formattable {
    Number(f64),
    Temporal(LocaleInput),
}

fn formattable<'s>(ctx: &mut ExecCtx<'_, 's>, arg: Option<Handle<'s>>) -> JsResult<Formattable> {
    if let Some(arg) = arg.filter(|&arg| ctx.get(arg) != Value::UNDEFINED) {
        if let Some(input) = temporal::locale_input(ctx, ctx.get(arg)) {
            Ok(Formattable::Temporal(input))
        } else {
            convert::to_number(ctx, arg).map(Formattable::Number)
        }
    } else {
        Ok(Formattable::Number(date::now(ctx)?))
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
    let input = formattable(ctx, args.get(0))?;
    format_inputs::<false>(ctx, &state, input, None)
}

fn format_to_parts<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    let state = state(ctx, ctx.get(this))?;
    let input = formattable(ctx, args.get(0))?;
    format_inputs::<true>(ctx, &state, input, None)
}

#[cfg(test)]
#[test]
fn a_date_style_can_be_a_closer_component_match() {
    use crate::api::{EvalOptions, JsEngine};
    let mut engine = JsEngine::new(crate::EngineLimits::default()).unwrap();
    let actual = engine
        .eval_to_string(
            r#"
        const f = new Intl.DateTimeFormat('ha', {
            timeZone:'UTC', weekday:'long', year:'numeric', month:'long', day:'numeric',
            hour:'2-digit', minute:'2-digit'
        });
        f.formatToParts(Date.UTC(2006,2,4,1,5)).map(p => p.type).join(' ');
    "#,
            EvalOptions::default(),
        )
        .unwrap();
    assert_eq!(
        actual,
        "weekday literal day literal month literal year literal hour literal minute"
    );
}

#[cfg(test)]
#[test]
fn numeric_months_use_the_short_date_time_join() {
    use crate::api::{EvalOptions, JsEngine};
    let mut engine = JsEngine::new(crate::EngineLimits::default()).unwrap();
    let actual = engine.eval_to_string(r#"
        const f = new Intl.DateTimeFormat('fr', {
            timeZone:'UTC', year:'numeric', month:'numeric', day:'numeric', hour:'2-digit', minute:'2-digit'
        });
        f.format(Date.UTC(2006,2,4,1,5));
    "#, EvalOptions::default()).unwrap();
    assert_eq!(actual, "04/03/2006 01:05");
}

#[cfg(test)]
#[test]
fn minutes_and_fractional_seconds_include_the_seconds_field() {
    use crate::api::{EvalOptions, JsEngine};
    let mut engine = JsEngine::new(crate::EngineLimits::default()).unwrap();
    let actual = engine.eval_to_string(r#"
        const f = new Intl.DateTimeFormat('ckb-IR', {
            timeZone:'UTC', calendar:'persian', numberingSystem:'arab', minute:'2-digit', fractionalSecondDigits:3
        });
        f.formatToParts(Date.UTC(2006,2,4,1,5,7,891)).map(p => p.type + ':' + p.value).join('|');
    "#, EvalOptions::default()).unwrap();
    assert_eq!(
        actual,
        "minute:٠٥|literal::|second:٠٧|literal:٫|fractionalSecond:٨٩١"
    );
}

#[cfg(test)]
#[test]
fn date_skeletons_treat_one_to_three_weekday_letters_as_short() {
    use crate::api::{EvalOptions, JsEngine};
    let mut engine = JsEngine::new(crate::EngineLimits::default()).unwrap();
    let actual = engine.eval_to_string(r#"
        const instant = Date.UTC(1999, 0, 13, 23, 58);
        const ja = new Intl.DateTimeFormat('ja', {timeZone:'UTC', weekday:'short', month:'short', day:'numeric'});
        const en = new Intl.DateTimeFormat('en-u-ca-japanese', {timeZone:'UTC', weekday:'short', day:'numeric'});
        [ja.format(instant), en.format(instant)].join('|')
    "#, EvalOptions::default()).unwrap();
    assert_eq!(actual, "1月13日(水)|13 Wed");
}

#[cfg(test)]
#[test]
fn flexible_day_periods_keep_language_rules_across_scripts() {
    use crate::api::{EvalOptions, JsEngine};
    let mut engine = JsEngine::new(crate::EngineLimits::default()).unwrap();
    let actual = engine.eval_to_string(r#"
        const f = new Intl.DateTimeFormat('zh-TW', {
            timeZone:'UTC', hour:'numeric', minute:'2-digit', dayPeriod:'short'
        });
        [1, 10].map(hour => f.formatToParts(Date.UTC(2006,2,4,hour,5)).find(p => p.type === 'dayPeriod').value).join('|')
    "#, EvalOptions::default()).unwrap();
    assert_eq!(actual, "凌晨|上午");
}

#[cfg(test)]
#[test]
fn time_ranges_spanning_local_dates_show_both_dates() {
    use crate::api::{EvalOptions, JsEngine};
    let mut engine = JsEngine::new(crate::EngineLimits::default()).unwrap();
    let actual = engine
        .eval_to_string(
            r#"
        const f = new Intl.DateTimeFormat('de', {
            timeZone:'America/Los_Angeles', hour:'2-digit', minute:'2-digit'
        });
        const start = 1285599629000;
        const end = start + 31 * 86400000;
        const dateSources = f.formatRangeToParts(start, end)
            .filter(p => p.type === 'day').map(p => p.source).join(',');
        [f.formatRange(start, end), dateSources, f.formatRange(start, start + 1)].join('|');
    "#,
            EvalOptions::default(),
        )
        .unwrap();
    assert_eq!(
        actual,
        "27.9.2010, 08:00\u{2009}–\u{2009}28.10.2010, 08:00|startRange,endRange|08:00"
    );
}

#[cfg(test)]
#[test]
fn date_range_uses_the_standard_join_for_a_shared_date() {
    use crate::api::{EvalOptions, JsEngine};
    let mut engine = JsEngine::new(crate::EngineLimits::default()).unwrap();
    let actual = engine
        .eval_to_string(
            r#"
        const f = new Intl.DateTimeFormat('de', {
            timeZone:'UTC', day:'numeric', month:'long', year:'numeric', hour:'2-digit', minute:'2-digit'
        });
        const start = 1285599629000;
        [f.format(start), f.formatRange(start, start + 7 * 3600000)].join('|');
    "#,
            EvalOptions::default(),
        )
        .unwrap();
    assert_eq!(
        actual,
        "27. September 2010 um 15:00|27. September 2010, 15:00–22:00 Uhr"
    );
}

#[cfg(test)]
#[test]
fn date_range_marks_literals_outside_endpoint_spans_as_shared() {
    use crate::api::{EvalOptions, JsEngine};
    let mut engine = JsEngine::new(crate::EngineLimits::default()).unwrap();
    let actual = engine
        .eval_to_string(
            r#"
        const f = new Intl.DateTimeFormat('de', {
            timeZone:'UTC', hour:'2-digit', minute:'2-digit'
        });
        const start = Date.UTC(2010,8,27,15);
        f.formatRangeToParts(start, start + 7 * 3600000).map(p => p.source + ':' + p.value).join('|');
    "#,
            EvalOptions::default(),
        )
        .unwrap();
    assert_eq!(
        actual,
        "startRange:15|startRange::|startRange:00|shared:–|endRange:22|endRange::|endRange:00|shared: Uhr"
    );
}

#[cfg(test)]
#[test]
fn date_range_keeps_cldr_numeric_day_and_month_widths() {
    use crate::api::{EvalOptions, JsEngine};
    let mut engine = JsEngine::new(crate::EngineLimits::default()).unwrap();
    let actual = engine
        .eval_to_string(
            r#"
        const f = new Intl.DateTimeFormat('en', {
            timeZone:'UTC', day:'2-digit', month:'2-digit', year:'2-digit'
        });
        const start = Date.UTC(2014,10,20), end = Date.UTC(2014,11,6);
        [f.format(end), f.formatRange(start, end)].join('|');
    "#,
            EvalOptions::default(),
        )
        .unwrap();
    assert_eq!(actual, "12/06/14|11/20/14\u{2009}–\u{2009}12/6/14");
}

#[cfg(test)]
#[test]
fn date_range_checks_clock_fields_above_the_displayed_precision() {
    use crate::api::{EvalOptions, JsEngine};
    let mut engine = JsEngine::new(crate::EngineLimits::default()).unwrap();
    let actual = engine
        .eval_to_string(
            r#"
        const a = Date.UTC(2019,2,10,1,23,45,321);
        const seconds = new Intl.DateTimeFormat('en', {timeZone:'UTC', second:'numeric'});
        const fraction = new Intl.DateTimeFormat('en', {timeZone:'UTC', fractionalSecondDigits:1});
        [seconds.formatRange(a, a + 100), seconds.formatRange(a, a + 3660000),
         fraction.formatRange(a, a + 1000), fraction.formatRange(a, a + 1)].join('|');
    "#,
            EvalOptions::default(),
        )
        .unwrap();
    assert_eq!(
        actual,
        "45|45\u{2009}–\u{2009}45|3\u{2009}–\u{2009}3|3\u{2009}–\u{2009}3"
    );
}

#[cfg(test)]
#[test]
fn omitted_calendar_fields_can_distinguish_day_ranges() {
    use crate::api::{EvalOptions, JsEngine};
    let mut engine = JsEngine::new(crate::EngineLimits::default()).unwrap();
    let actual = engine
        .eval_to_string(
            r#"
        const d = new Intl.DateTimeFormat('en', {timeZone:'UTC', day:'numeric'});
        const md = new Intl.DateTimeFormat('en', {timeZone:'UTC', day:'numeric', month:'long'});
        const ed = new Intl.DateTimeFormat('en', {timeZone:'UTC', day:'numeric', weekday:'short'});
        const a = Date.UTC(2007,9,10), b = Date.UTC(2007,10,10), c = Date.UTC(2008,9,10);
        [d.formatRange(a,b), d.formatRange(a,c), md.formatRange(a,c), ed.formatRange(a,c), d.format(a)].join('|');
    "#,
            EvalOptions::default(),
        )
        .unwrap();
    assert_eq!(
        actual,
        "10/10\u{2009}–\u{2009}11/10|10/10/2007\u{2009}–\u{2009}10/10/2008|October 10, 2007\u{2009}–\u{2009}October 10, 2008|10 Wed\u{2009}–\u{2009}10 Fri|10"
    );
}

#[cfg(test)]
#[test]
fn date_range_checks_calendar_fields_before_rendering() {
    use crate::api::{EvalOptions, JsEngine};
    let mut engine = JsEngine::new(crate::EngineLimits::default()).unwrap();
    let actual = engine
        .eval_to_string(
            r#"
        const y = new Intl.DateTimeFormat('en', {timeZone:'UTC', year:'2-digit'});
        const m = new Intl.DateTimeFormat('en', {timeZone:'UTC', month:'long'});
        const e = new Intl.DateTimeFormat('en', {timeZone:'UTC', weekday:'narrow'});
        const a = Date.UTC(2000,0,1), b = Date.UTC(2100,0,1);
        [y.formatRange(a,b), m.formatRange(a,b), m.formatRange(a,a+86400000),
         e.formatRange(Date.UTC(2026,0,1),Date.UTC(2026,0,8))].join('|');
    "#,
            EvalOptions::default(),
        )
        .unwrap();
    assert_eq!(
        actual,
        "00\u{2009}–\u{2009}00|January\u{2009}–\u{2009}January|January|T\u{2009}–\u{2009}T"
    );
}

#[cfg(test)]
#[test]
fn date_range_matches_patterns_for_date_components_from_a_style() {
    use crate::api::{EvalOptions, JsEngine};
    let mut engine = JsEngine::new(crate::EngineLimits::default()).unwrap();
    let actual = engine
        .eval_to_string(
            r#"
        const f = new Intl.DateTimeFormat('en', {
            timeZone:'UTC', year:'numeric', month:'long', day:'numeric', weekday:'long'
        });
        f.formatRange(Date.UTC(2007,9,10),Date.UTC(2007,10,10));
    "#,
            EvalOptions::default(),
        )
        .unwrap();
    assert_eq!(
        actual,
        "Wednesday, October 10\u{2009}–\u{2009}Saturday, November 10, 2007"
    );
}

#[cfg(test)]
#[test]
fn date_range_uses_flexible_day_period_interval_patterns() {
    use crate::api::{EvalOptions, JsEngine};
    let mut engine = JsEngine::new(crate::EngineLimits::default()).unwrap();
    let actual = engine
        .eval_to_string(
            r#"
        const f = new Intl.DateTimeFormat('zh-HK', {
            timeZone:'UTC', hour:'numeric', hour12:true, dayPeriod:'short'
        });
        f.formatRange(Date.UTC(2010,8,27,10),Date.UTC(2010,8,27,13));
    "#,
            EvalOptions::default(),
        )
        .unwrap();
    assert_eq!(actual, "上午10時 – 下午1時");
}

#[cfg(test)]
#[test]
fn unrequested_era_can_be_omitted_by_a_calendar_interval() {
    use crate::api::{EvalOptions, JsEngine};
    let mut engine = JsEngine::new(crate::EngineLimits::default()).unwrap();
    let actual = engine
        .eval_to_string(
            r#"
        const implicit = new Intl.DateTimeFormat('th', {timeZone:'UTC', year:'numeric'});
        const explicit = new Intl.DateTimeFormat('th', {timeZone:'UTC', year:'numeric', era:'short'});
        const start = Date.UTC(2007,9,10), end = Date.UTC(2008,9,10);
        [implicit.format(start), implicit.formatRange(start,end),
         explicit.formatRangeToParts(start,end).some(p => p.type==='era')].join('|');
    "#,
            EvalOptions::default(),
        )
        .unwrap();
    assert_eq!(actual, "พ.ศ. 2550|2550–2551|true");
}

#[cfg(test)]
#[test]
fn zone_names_include_the_signed_zero_when_formatted_as_offsets() {
    use crate::api::{EvalOptions, JsEngine};
    let mut engine = JsEngine::new(crate::EngineLimits::default()).unwrap();
    let actual = engine.eval_to_string(r#"
        ['shortOffset','longOffset','short','long'].map(timeZoneName => new Intl.DateTimeFormat('en', {
            timeZone:'Europe/London', timeZoneName
        }).formatToParts(Date.UTC(2004,0,15)).find(p => p.type === 'timeZoneName').value).join('|');
    "#, EvalOptions::default()).unwrap();
    assert_eq!(actual, "GMT+0|GMT+00:00|GMT+0|GMT+00:00");
}

#[cfg(test)]
#[test]
fn zone_names_respect_cldr_no_inheritance_markers() {
    use crate::api::{EvalOptions, JsEngine};
    let mut engine = JsEngine::new(crate::EngineLimits::default()).unwrap();
    let actual = engine
        .eval_to_string(
            r#"
        ['en-US','en-GB'].map(locale => new Intl.DateTimeFormat(locale, {
            timeZone:'America/Los_Angeles', timeZoneName:'short'
        }).formatToParts(Date.UTC(2004,0,15)).find(p => p.type === 'timeZoneName').value).join('|');
    "#,
            EvalOptions::default(),
        )
        .unwrap();
    assert_eq!(actual, "PST|GMT-8");
}

#[cfg(test)]
#[test]
fn zone_names_use_metazone_offsets_for_daylight_labels() {
    use crate::api::{EvalOptions, JsEngine};
    let mut engine = JsEngine::new(crate::EngineLimits::default()).unwrap();
    let actual = engine.eval_to_string(r#"
        const f = new Intl.DateTimeFormat('en', {timeZone:'Europe/Dublin', timeZoneName:'long'});
        [0,6].map(month => f.formatToParts(Date.UTC(2013,month,15)).find(p => p.type === 'timeZoneName').value).join('|');
    "#, EvalOptions::default()).unwrap();
    assert_eq!(actual, "GMT+00:00|Irish Standard Time");
}

#[cfg(test)]
#[test]
fn zone_names_use_the_standard_name_without_nearby_daylight_time() {
    use crate::api::{EvalOptions, JsEngine};
    let mut engine = JsEngine::new(crate::EngineLimits::default()).unwrap();
    let actual = engine.eval_to_string(r#"
        const names = [ ['en','America/Phoenix','shortGeneric',2004,6], ['en','America/Denver','shortGeneric',2004,6],
                        ['en','America/Denver','shortGeneric',2004,0], ['en','America/Denver','shortGeneric',2500,0],
                        ['en','Asia/Kolkata','longGeneric',2004,6], ['ja','Asia/Tokyo','longGeneric',2004,6] ];
        names.map(([locale,timeZone,timeZoneName,year,month]) => new Intl.DateTimeFormat(locale, {
            timeZone,timeZoneName
        }).formatToParts(Date.UTC(year,month,15)).find(p => p.type === 'timeZoneName').value).join('|');
    "#, EvalOptions::default()).unwrap();
    assert_eq!(actual, "MST|MT|MT|MT|India Standard Time|日本標準時");
}

#[cfg(test)]
#[test]
fn generic_zone_names_use_localized_cities_and_territories() {
    use crate::api::{EvalOptions, JsEngine};
    let mut engine = JsEngine::new(crate::EngineLimits::default()).unwrap();
    let actual = engine.eval_to_string(r#"
        const cases = [ ['de','US/Pacific','shortGeneric'], ['zh','America/Los_Angeles','shortGeneric'],
                        ['en','Europe/London','shortGeneric'], ['en','Antarctica/Troll','longGeneric'],
                        ['en','Antarctica/Troll','long'], ['en','Etc/GMT+3','shortGeneric'] ];
        cases.map(([locale,timeZone,timeZoneName]) => new Intl.DateTimeFormat(locale, {
            timeZone,timeZoneName
        }).formatToParts(Date.UTC(2024,6,1)).find(p => p.type === 'timeZoneName').value).join('|');
    "#, EvalOptions::default()).unwrap();
    assert_eq!(
        actual,
        "Los Angeles (Ortszeit)|洛杉矶时间|United Kingdom Time|Troll Station Time|GMT+02:00|GMT-3"
    );
}

#[cfg(test)]
#[test]
fn generic_metazone_names_use_the_requested_region_to_disambiguate() {
    use crate::api::{EvalOptions, JsEngine};
    let mut engine = JsEngine::new(crate::EngineLimits::default()).unwrap();
    let actual = engine.eval_to_string(r#"
        function name(locale, year) {
            return new Intl.DateTimeFormat(locale, {timeZone:'America/Chicago', timeZoneName:'longGeneric'})
                .formatToParts(Date.UTC(year,6,15)).find(p => p.type === 'timeZoneName').value;
        }
        [name('en-MX',1995), name('en-MX',2004), name('en-US',1995)].join('|');
    "#, EvalOptions::default()).unwrap();
    assert_eq!(
        actual,
        "Central Time (United States)|Central Time|Central Time"
    );
}

#[cfg(test)]
#[test]
fn chinese_date_styles_keep_the_local_day_numbering() {
    use crate::EngineLimits;
    use crate::api::{EvalOptions, JsEngine};

    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let actual = engine
        .eval_to_string(
            r#"
        const make = locale => new Intl.DateTimeFormat(locale, {
            calendar:'chinese', dateStyle:'full', timeZone:'UTC'
        });
        const format = make('zh'), date = Date.UTC(2020, 4, 23);
        const day = (f, date) => f.formatToParts(date).find(p => p.type === 'day').value;
        [format.format(date), day(format, Date.UTC(2020, 5, 12)),
         day(make('zh-Hant-HK'), date)].join('|')
    "#,
            EvalOptions::default(),
        )
        .unwrap();
    assert_eq!(actual, "2020庚子年闰四月初一星期六|廿一|1");
}

#[cfg(test)]
#[test]
fn a_standard_name_shared_with_the_metazone_can_need_a_location() {
    use crate::api::{EvalOptions, JsEngine};
    let mut engine = JsEngine::new(crate::EngineLimits::default()).unwrap();
    let actual = engine.eval_to_string(r#"
        const cases = [['en-GB','Africa/Algiers'], ['de','Africa/Algiers'],
                       ['en-GB','Europe/Kaliningrad'], ['es','Africa/Tunis']];
        cases.map(([locale,timeZone]) => new Intl.DateTimeFormat(locale, {timeZone,timeZoneName:'shortGeneric'})
            .formatToParts(Date.UTC(2024,6,15,12)).find(p => p.type === 'timeZoneName').value).join('|');
    "#, EvalOptions::default()).unwrap();
    assert_eq!(
        actual,
        "CET (Algiers)|MEZ (Algier)|EET (Kaliningrad)|CET (Túnez)"
    );
}

#[cfg(test)]
#[test]
fn buddhist_week_year_follows_the_local_week() {
    use crate::EngineLimits;
    use crate::api::{EvalOptions, JsEngine};

    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let actual = engine
        .eval_to_string(
            r#"
        const f = new Intl.DateTimeFormat('te-u-ca-buddhist', {
            year:'numeric', month:'long', timeZone:'UTC', numberingSystem:'latn'
        });
        const a = Date.UTC(2026, 11, 26), b = Date.UTC(2026, 11, 27);
        const years = parts => parts.filter(p => p.type === 'year').map(p => p.value).join(',');
        [f.resolvedOptions().year, years(f.formatToParts(a)), years(f.formatToParts(b)),
         years(f.formatRangeToParts(a, b))].join('|')
    "#,
            EvalOptions::default(),
        )
        .unwrap();
    assert_eq!(actual, "numeric|2026|2027|2026,2027");
}

#[cfg(test)]
#[test]
fn generic_zone_reference_uses_cldr_daylight_offsets() {
    use crate::api::{EvalOptions, JsEngine};
    let mut engine = JsEngine::new(crate::EngineLimits::default()).unwrap();
    let actual = engine.eval_to_string(r#"
        const f = new Intl.DateTimeFormat('en-ZA', {timeZone:'Africa/Windhoek',timeZoneName:'shortGeneric'});
        [1995,2004].map(year => f.formatToParts(Date.UTC(year,6,15,12))
            .find(p => p.type === 'timeZoneName').value).join('|');
    "#, EvalOptions::default()).unwrap();
    assert_eq!(actual, "WAT|WAT");
}

#[cfg(test)]
#[test]
fn default_locale_keeps_its_region_for_generic_zone_names() {
    use crate::api::{EvalOptions, JsEngine};
    let mut engine = JsEngine::new(crate::EngineLimits::default()).unwrap();
    engine.set_locale("en-MX").unwrap();
    let actual = engine.eval_to_string(r#"
        [undefined, 'en-MX'].map(locale => new Intl.DateTimeFormat(locale, {
            timeZone:'America/Chicago', timeZoneName:'longGeneric'
        }).formatToParts(Date.UTC(1995,6,15,12)).find(p => p.type === 'timeZoneName').value).join('|');
    "#, EvalOptions::default()).unwrap();
    assert_eq!(
        actual,
        "Central Time (United States)|Central Time (United States)"
    );
}

#[cfg(test)]
#[test]
fn japanese_textual_era_years_use_their_cldr_numbering() {
    use crate::api::{EvalOptions, JsEngine};
    let mut engine = JsEngine::new(crate::EngineLimits::default()).unwrap();
    let actual = engine.eval_to_string(r#"
        const make = options => new Intl.DateTimeFormat('ja-u-ca-japanese', {timeZone:'UTC', ...options});
        const after = Date.UTC(1989,0,15), before = Date.UTC(1989,0,5), next = Date.UTC(1990,0,15);
        const full = make({year:'numeric',era:'short',month:'short',day:'numeric'});
        const long = make({dateStyle:'long', numberingSystem:'arab'});
        const short = make({dateStyle:'short', numberingSystem:'arab'});
        [full.formatRange(before,after), long.format(after), long.format(next), short.format(after)].join('|');
    "#, EvalOptions::default()).unwrap();
    assert_eq!(
        actual,
        "昭和64年1月5日～平成元年1月15日|平成元年١月١٥日|平成2年١月١٥日|H١/١/١٥"
    );
}

#[cfg(test)]
#[test]
fn lunisolar_ranges_track_related_year_and_year_name_independently() {
    use crate::api::{EvalOptions, JsEngine};
    let mut engine = JsEngine::new(crate::EngineLimits::default()).unwrap();
    let actual = engine
        .eval_to_string(
            r#"
        ['chinese','dangi'].map(calendar => {
            const f = new Intl.DateTimeFormat('en-US', {calendar,timeZone:'UTC'});
            return f.formatRangeToParts(Date.UTC(2000,0,1),Date.UTC(1900,0,1))
                .filter(p => p.type === 'relatedYear').map(p => p.source+':'+p.value).join(',');
        }).join('|');
    "#,
            EvalOptions::default(),
        )
        .unwrap();
    assert_eq!(
        actual,
        "startRange:1999,endRange:1899|startRange:1999,endRange:1899"
    );
}

#[cfg(test)]
#[test]
fn unnamed_zero_offset_keeps_its_default_zone_name() {
    use crate::api::{EvalOptions, JsEngine};
    let mut engine = JsEngine::new(crate::EngineLimits::default()).unwrap();
    let actual = engine
        .eval_to_string(
            r#"
        const zdt = new Temporal.ZonedDateTime(0n, '+00:00');
        const f = new Intl.DateTimeFormat('en', {timeZone:'+00:00', timeZoneName:'longOffset'});
        [zdt.toLocaleString('en').split(' ').at(-1),
         f.formatToParts(0).find(p => p.type === 'timeZoneName').value].join('|');
    "#,
            EvalOptions::default(),
        )
        .unwrap();
    assert_eq!(actual, "GMT|GMT+00:00");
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
    let start = formattable(ctx, Some(start))?;
    let end = formattable(ctx, Some(end))?;
    format_inputs::<PARTS>(ctx, &state, start, Some(end))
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
    let state = create(ctx, args, required, defaults, None)?;
    format_inputs::<false>(ctx, &state, Formattable::Number(timestamp as f64), None)
}

pub(in crate::builtins) fn temporal_locale_string<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    args: Args<'s>,
    mut input: LocaleInput,
) -> JsResult<Value> {
    let required = match input.kind {
        LocaleKind::Date | LocaleKind::YearMonth | LocaleKind::MonthDay => Required::Date,
        LocaleKind::Time => Required::Time,
        _ => Required::Any,
    };
    let state = create(ctx, args, required, Defaults::Date, input.zone.take())?;
    let format = temporal_format(ctx, &state, input.kind, input.calendar)?;
    let id = state.zone_id();
    let date = temporal_fields(ctx, format, &state, id.as_str(), &input)?;
    output::<false>(ctx, format, date, None)
}

const DATE: &[Field] = &[
    Field::Weekday,
    Field::Era,
    Field::Year,
    Field::Month,
    Field::Day,
];
const TIME: &[Field] = &[
    Field::DayPeriod,
    Field::Hour,
    Field::Minute,
    Field::Second,
    Field::Fraction,
];
const DATE_DEFAULTS: &[Field] = &[Field::Year, Field::Month, Field::Day];
const TIME_DEFAULTS: &[Field] = &[Field::Hour, Field::Minute, Field::Second];

fn temporal_format(
    ctx: &mut ExecCtx<'_, '_>,
    state: &State,
    kind: LocaleKind,
    calendar: Option<Calendar>,
) -> JsResult<Format> {
    let mut options = state.options;
    let exact = matches!(kind, LocaleKind::MonthDay | LocaleKind::YearMonth);
    if let Some(calendar) = calendar
        && calendar != options.calendar
        && (exact || calendar != Calendar::Iso)
    {
        return Err(ctx.throw_range_error("The date and formatter use different calendars"));
    }
    let (date_fields, date_defaults): (&[Field], &[Field]) = match kind {
        LocaleKind::Time => (&[], &[]),
        LocaleKind::YearMonth => (
            &[Field::Year, Field::Month, Field::Era],
            &[Field::Year, Field::Month],
        ),
        LocaleKind::MonthDay => (&[Field::Month, Field::Day], &[Field::Month, Field::Day]),
        _ => (DATE, DATE_DEFAULTS),
    };
    let (time_fields, time_defaults): (&[Field], &[Field]) = match kind {
        LocaleKind::Date | LocaleKind::YearMonth | LocaleKind::MonthDay => (&[], &[]),
        _ => (TIME, TIME_DEFAULTS),
    };
    let has_zone = matches!(kind, LocaleKind::Instant | LocaleKind::Zoned);
    let allowed = |field: Field| {
        date_fields.contains(&field)
            || time_fields.contains(&field)
            || field == Field::Zone && has_zone
    };
    if options.date_style.is_some() || options.time_style.is_some() {
        options.date_style = options.date_style.filter(|_| !date_fields.is_empty());
        options.time_style = options.time_style.filter(|_| !time_fields.is_empty());
        if options.date_style.is_none() && options.time_style.is_none() {
            return Err(ctx.throw_type_error("The date and formatter have no fields in common"));
        }
        if exact && options.date_style.is_some() {
            let widths = state.format.resolved();
            for &field in date_fields {
                if let Some(width) = widths.get(field) {
                    options.request.set(field, width);
                }
            }
            options.date_style = None;
        }
    } else {
        let explicit_fields =
            options
                .request
                .has(&[Field::Weekday, Field::Year, Field::Month, Field::Day])
                || options.request.has(TIME);
        for field in Field::ALL {
            if !allowed(field) {
                options.request.widths[field as usize] = None;
            }
        }
        if explicit_fields {
            if !options.request.has(&Field::ALL) {
                return Err(ctx.throw_type_error("The date and formatter have no fields in common"));
            }
        } else {
            for &field in date_defaults.iter().chain(time_defaults) {
                options.request.set(field, Width::Numeric);
            }
            if kind == LocaleKind::Zoned && options.request.get(Field::Zone).is_none() {
                options.request.set(Field::Zone, Width::Short);
            }
        }
    }
    let format = Format::new(options, || ctx.tick_interrupt(1))?;
    Ok(if has_zone {
        format
    } else {
        format.without_zone()
    })
}

fn format_inputs<const PARTS: bool>(
    ctx: &mut ExecCtx<'_, '_>,
    state: &State,
    start: Formattable,
    end: Option<Formattable>,
) -> JsResult<Value> {
    let id = state.zone_id();
    let id = id.as_str();
    match (start, end) {
        (Formattable::Number(start), end @ (Some(Formattable::Number(_)) | None)) => {
            let start = clipped(ctx, start)?;
            let end = if let Some(Formattable::Number(end)) = end {
                Some(clipped(ctx, end)?)
            } else {
                None
            };
            let mut make = |timestamp: i64| {
                fields(
                    ctx,
                    state.format,
                    state,
                    id,
                    i128::from(timestamp) * 1_000_000,
                )
            };
            let start = make(start)?;
            let end = end.map(make).transpose()?;
            output::<PARTS>(ctx, state.format, start, end)
        }
        (Formattable::Temporal(start), end @ (Some(Formattable::Temporal(_)) | None)) => {
            let end = if let Some(Formattable::Temporal(end)) = end {
                Some(end)
            } else {
                None
            };
            if start.kind == LocaleKind::Zoned
                || end.as_ref().is_some_and(|end| start.kind != end.kind)
            {
                return Err(
                    ctx.throw_type_error("The formatter requires matching supported date types")
                );
            }
            if end
                .as_ref()
                .is_some_and(|end| start.calendar != end.calendar)
            {
                return Err(
                    ctx.throw_range_error("The date range endpoints use different calendars")
                );
            }
            let format = temporal_format(ctx, state, start.kind, start.calendar)?;
            let mut make = |input| temporal_fields(ctx, format, state, id, input);
            let start = make(&start)?;
            let end = end.as_ref().map(make).transpose()?;
            output::<PARTS>(ctx, format, start, end)
        }
        _ => Err(ctx.throw_type_error("The date range endpoints have different types")),
    }
}

fn temporal_fields<'a>(
    ctx: &mut ExecCtx<'_, '_>,
    format: Format,
    state: &State,
    zone_id: &'a str,
    input: &LocaleInput,
) -> JsResult<DateFields<'a>> {
    if matches!(input.kind, LocaleKind::Instant | LocaleKind::Zoned) {
        fields(ctx, format, state, zone_id, input.nanos)
    } else {
        Ok(local_fields(
            format.calendar,
            input.nanos,
            ZoneFields {
                id: "",
                utc: false,
                offset: 0,
                daylight: false,
                stable_standard: false,
                partial_location: false,
                epoch_seconds: 0,
            },
        ))
    }
}

#[derive(Clone, Copy)]
struct CachedZoneName {
    offset: i32,
    label: SpecificZoneName,
}

// Changing the engine's locale or zone drops the cache. The platform locale
// also has a key because the process environment can change independently.
pub(crate) struct LocalZoneNames {
    platform: Option<Charged<String>>,
    locale: DateLocale,
    entries: [Option<CachedZoneName>; 2],
}

impl LocalZoneNames {
    fn tracked(
        ledger: &HeapLedger,
        platform: Option<String>,
        locale: DateLocale,
        slot: usize,
        entry: CachedZoneName,
    ) -> AllocResult<TrackedBox<Self>> {
        let platform = platform
            .map(|name| {
                let charge = Charge::reserve(ledger, name.capacity())?;
                Ok(Charged(name, charge))
            })
            .transpose()?;
        let mut entries = [None; 2];
        entries[slot] = Some(entry);
        TrackedBox::new(
            ledger,
            Self {
                platform,
                locale,
                entries,
            },
        )
    }
}

pub(in crate::builtins) fn local_zone_name(
    ctx: &mut ExecCtx<'_, '_>,
    zone: &time_zone::TimeZone,
    epoch_seconds: i64,
    offset: i32,
) -> Option<&'static str> {
    if matches!(zone, time_zone::TimeZone::Fixed(_)) {
        return None;
    }
    let platform = ctx
        .runtime
        .locale
        .is_none()
        .then(platform_locale_name)
        .flatten();
    let daylight = zone.is_daylight(epoch_seconds);
    let slot = usize::from(daylight);
    let lookup = |locale: DateLocale| {
        let id = (!matches!(zone, time_zone::TimeZone::Utc(_))).then(|| zone.id());
        let id = id.as_ref().map_or("Etc/UTC", |id| id.as_str());
        let label = locale.specific_zone_name_span(id, epoch_seconds, offset, daylight, true);
        CachedZoneName { offset, label }
    };
    if let Some(cache) =
        ctx.runtime.local_zone_names.as_mut().filter(|cache| {
            cache.platform.as_ref().map(|name| name.0.as_str()) == platform.as_deref()
        })
    {
        if let Some(entry) = cache.entries[slot]
            && entry.offset == offset
            && entry.label.covers(epoch_seconds)
        {
            return entry.label.name();
        }
        let entry = lookup(cache.locale);
        cache.entries[slot] = Some(entry);
        return entry.label.name();
    }
    ctx.runtime.clear_local_zone_names();
    let locale = if let Some(host) = &ctx.runtime.locale {
        DateLocale::lookup(&host.0)
    } else {
        platform
            .as_deref()
            .and_then(sandbolt_intl::posix_locale)
            .as_ref()
            .and_then(DateLocale::lookup)
    }
    .unwrap_or_else(DateLocale::fallback);
    let entry = lookup(locale);
    ctx.runtime.local_zone_names =
        LocalZoneNames::tracked(&ctx.heap().ledger, platform, locale, slot, entry).ok();
    entry.label.name()
}

fn fields<'a>(
    ctx: &mut ExecCtx<'_, '_>,
    format: Format,
    state: &State,
    zone_id: &'a str,
    timestamp: i128,
) -> JsResult<DateFields<'a>> {
    let zone = &state.zone;
    let epoch_seconds = timestamp.div_euclid(1_000_000_000) as i64;
    let offset = zone.offset_seconds(epoch_seconds);
    let mut zone = ZoneFields {
        id: if matches!(zone, time_zone::TimeZone::Fixed(_)) {
            ""
        } else {
            zone_id
        },
        utc: matches!(zone, time_zone::TimeZone::Utc(_)),
        offset,
        daylight: zone.is_daylight(epoch_seconds),
        stable_standard: format.uses_generic_zone() && zone.has_stable_standard_time(epoch_seconds),
        partial_location: false,
        epoch_seconds,
    };
    let wall = timestamp + i128::from(offset) * 1_000_000_000;
    if let Some(reference) = format.generic_zone_reference(zone, state.zone_region()) {
        let (time, offset, daylight) = time_zone::reference_offset(ctx, reference, wall)?;
        zone.partial_location = zone.reference_differs(reference, time, offset, daylight);
    }
    Ok(local_fields(format.calendar, wall, zone))
}

fn local_fields(calendar: Calendar, timestamp: i128, zone: ZoneFields<'_>) -> DateFields<'_> {
    const DAY: i128 = 86_400_000_000_000;
    let day = timestamp.div_euclid(DAY) as i64;
    let time = timestamp.rem_euclid(DAY) as u64;
    let sec = (time / 1_000_000_000) as u32;
    let date = calendar.fields(day);
    DateFields {
        epoch_day: day,
        era: date.era,
        year: i64::from(date.era_year.unwrap_or(date.year)),
        month: u32::from(date.month_code.number),
        month_leap: date.month_code.leap,
        in_leap_year: date.in_leap_year,
        day: u32::from(date.day),
        weekday: (day + 4).rem_euclid(7) as u32,
        hour: sec / 3600,
        minute: sec / 60 % 60,
        second: sec % 60,
        nanosecond: (time % 1_000_000_000) as u32,
        zone,
    }
}

fn output<const PARTS: bool>(
    ctx: &mut ExecCtx<'_, '_>,
    format: Format,
    start: DateFields<'_>,
    range: Option<DateFields<'_>>,
) -> JsResult<Value> {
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
        format.range(start, end, &mut emit)?;
    } else {
        format.parts(start, &mut emit)?;
    }
    if let Some(array) = result {
        Ok(array)
    } else {
        let string = ctx.new_utf16(&text)?;
        Ok(ctx.get(string))
    }
}
