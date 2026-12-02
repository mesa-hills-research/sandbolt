use sandbolt_intl::decimal::{DigitOptions, MathematicalValue, RoundingMode, RoundingPriority};
use sandbolt_intl::number::{
    CurrencyDisplay, Grouping, Notation, NumberFormat, NumberLocale, NumberingSystem, RangeLayer,
    SignDisplay, Sink, Style, Unit, Width, currency_digits,
};

use super::*;
use crate::atom::Atom;
use crate::object::BoundFunctionData;
use crate::value::Abrupt;

#[derive(Clone, Copy, Debug)]
pub struct NumberFormatData {
    format: NumberFormat,
    locale_extension: bool,
    bound: Option<ObjId>,
}

impl crate::gc::Trace for NumberFormatData {
    fn trace(&self, tracer: &crate::gc::Tracer<'_>) {
        self.bound.trace(tracer);
    }
}

pub(in crate::builtins) static NUMBER_FORMAT: [Native; 6] = [
    Native::constructor("NumberFormat", 0, construct),
    Native::getter("format", format_getter),
    Native::method("formatToParts", 1, format_to_parts),
    Native::method("formatRange", 2, format_range::<false>),
    Native::method("formatRangeToParts", 2, format_range::<true>),
    Native::method("resolvedOptions", 0, resolved_options),
];

pub(in crate::builtins) static NUMBER_STATICS: [Native; 1] =
    [Native::method("supportedLocalesOf", 1, supported_locales)];

pub(in crate::builtins) static NUMBER_BOUND: [Native; 1] = [Native::method("", 1, format_bound)];

fn construct<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>, args: Args<'s>) -> JsResult<Value> {
    let target = ctx.new_target();
    let object = new_object(ctx, target, family::NUMBER_FORMAT_PROTO)?;
    let data = read_options(ctx, args)?;
    let value = initialize(ctx, object, data, ObjectKind::NumberFormat)?;
    if target.is_none() {
        let constructor = ctx.intrinsic(family::NUMBER_FORMAT_CTOR)?;
        let constructor = ctx.root(Value::object(constructor))?;
        if super::super::core::ordinary_has_instance(ctx, constructor, this)? == Value::bool(true) {
            return define_legacy_fallback(
                ctx,
                this,
                object,
                "Cannot initialize legacy Intl.NumberFormat",
            );
        }
    }
    Ok(value)
}

pub(super) fn supported_locales<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    _: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    supported_locales_with(ctx, args, NumberLocale::lookup)
}

pub(super) fn supported_locales_with<'s, T>(
    ctx: &mut ExecCtx<'_, 's>,
    args: Args<'s>,
    lookup: impl Fn(&Locale) -> Option<T>,
) -> JsResult<Value> {
    let names = locale_list(ctx, args.get(0))?;
    let options = options(ctx, args.get(1), true)?;
    matcher(ctx, options)?;
    let result = ctx.new_array()?;
    let output = ctx.get(result);
    let mut index = 0;
    for name in names.iter() {
        if match_name(ctx, name, &lookup)?.is_some() {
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

pub(super) fn numbering_option<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    opts: Option<Handle<'s>>,
) -> JsResult<Option<NumberingSystem>> {
    let Some(text) = option_text(ctx, opts, "numberingSystem")? else {
        return Ok(None);
    };
    if !text
        .split('-')
        .all(|p| (3..=8).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_alphanumeric()))
    {
        return Err(ctx.throw_range_error("Invalid numbering system"));
    }
    Ok(NumberingSystem::lookup(&text))
}

pub(super) fn resolve_number_locale(
    ctx: &mut ExecCtx<'_, '_>,
    names: &[Charged<String>],
    numbering: Option<NumberingSystem>,
) -> JsResult<(NumberLocale, NumberingSystem, bool)> {
    resolve_locale(
        ctx,
        names,
        |requested| {
            let locale = NumberLocale::lookup(requested)?;
            let from_tag = requested.keyword("nu").and_then(NumberingSystem::lookup);
            let use_extension =
                from_tag.is_some() && numbering.is_none_or(|numbering| Some(numbering) == from_tag);
            Some((
                locale,
                numbering
                    .or(from_tag)
                    .unwrap_or_else(|| locale.numbering_system()),
                use_extension,
            ))
        },
        || {
            let locale = NumberLocale::fallback();
            (
                locale,
                numbering.unwrap_or_else(|| locale.numbering_system()),
                false,
            )
        },
    )
}

pub(super) fn resolved_locale<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    locale: NumberLocale,
    system: NumberingSystem,
    use_extension: bool,
) -> JsResult<Handle<'s>> {
    if !use_extension {
        return ctx.new_string(locale.name());
    }
    let name = ctx.new_string(locale.name())?;
    let key = ctx.new_string("-u-nu-")?;
    let system = ctx.new_string(system.name())?;
    let prefix = ctx.concat_strings(name, key)?;
    ctx.concat_strings(prefix, system)
}

fn read_options<'s>(ctx: &mut ExecCtx<'_, 's>, args: Args<'s>) -> JsResult<NumberFormatData> {
    let names = locale_list(ctx, args.get(0))?;
    let opts = options(ctx, args.get(1), true)?;
    matcher(ctx, opts)?;
    let numbering = numbering_option(ctx, opts)?;
    let (locale, system, locale_extension) = resolve_number_locale(ctx, &names, numbering)?;
    let style = enum_option(
        ctx,
        opts,
        "style",
        &[("decimal", 0), ("percent", 1), ("currency", 2), ("unit", 3)],
        0,
    )?;
    let currency = option_text(ctx, opts, "currency")?
        .map(|value| {
            let mut code = [0; 3];
            if value.len() != 3 || !value.bytes().all(|b| b.is_ascii_alphabetic()) {
                return Err(ctx.throw_range_error("Invalid currency code"));
            }
            for (byte, c) in code.iter_mut().zip(value.bytes()) {
                *byte = c.to_ascii_uppercase();
            }
            Ok(code)
        })
        .transpose()?;
    if style == 2 && currency.is_none() {
        return Err(ctx.throw_type_error("Missing currency code"));
    }
    let display = enum_option(
        ctx,
        opts,
        "currencyDisplay",
        CurrencyDisplay::NAMES,
        CurrencyDisplay::Symbol,
    )?;
    let accounting = enum_option(
        ctx,
        opts,
        "currencySign",
        &[("standard", false), ("accounting", true)],
        false,
    )?;
    let unit = option_text(ctx, opts, "unit")?
        .map(|value| Unit::parse(&value).ok_or_else(|| ctx.throw_range_error("Invalid unit")))
        .transpose()?;
    if style == 3 && unit.is_none() {
        return Err(ctx.throw_type_error("Missing unit"));
    }
    let width = enum_option(ctx, opts, "unitDisplay", Width::NAMES, Width::Short)?;
    let style = match style {
        1 => Style::Percent,
        2 => Style::Currency {
            code: currency.unwrap(),
            display,
            accounting,
        },
        3 => Style::Unit {
            unit: unit.unwrap(),
            width,
        },
        _ => Style::Decimal,
    };
    let notation = enum_option(ctx, opts, "notation", Notation::NAMES, Notation::Standard)?;
    let (min, max) = match style {
        Style::Currency { code, .. } if notation == Notation::Standard => {
            let n = currency_digits(&code);
            (n, n)
        }
        Style::Percent => (0, 0),
        _ => (0, 3),
    };
    let digits = digit_options(ctx, opts, min, max, notation == Notation::Compact)?;
    let compact_display = enum_option(
        ctx,
        opts,
        "compactDisplay",
        &Width::NAMES[..2],
        Width::Short,
    )?;
    let grouping_default = if notation == Notation::Compact {
        Grouping::Min2
    } else {
        Grouping::Auto
    };
    let grouping = grouping_option(ctx, opts, grouping_default)?;
    let sign = enum_option(
        ctx,
        opts,
        "signDisplay",
        SignDisplay::NAMES,
        SignDisplay::Auto,
    )?;
    let format = NumberFormat {
        locale,
        system,
        style,
        notation,
        digits,
        sign,
        grouping,
        compact_display,
    };
    Ok(NumberFormatData {
        format,
        locale_extension,
        bound: None,
    })
}

pub(super) fn number_option<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    value: Option<Handle<'s>>,
    min: u16,
    max: u16,
) -> JsResult<Option<u16>> {
    value
        .map(|value| {
            let number = convert::to_number(ctx, value)?;
            if !(f64::from(min)..=f64::from(max)).contains(&number) {
                return Err(ctx.throw_range_error("Intl number option out of range"));
            }
            Ok(number as u16)
        })
        .transpose()
}

pub(super) fn digit_options<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    opts: Option<Handle<'s>>,
    min_default: u8,
    mut max_default: u8,
    compact: bool,
) -> JsResult<DigitOptions> {
    let min_integer = option(ctx, opts, "minimumIntegerDigits")?;
    let min_integer = number_option(ctx, min_integer, 1, 21)?.unwrap_or(1) as u8;
    let min_fd = option(ctx, opts, "minimumFractionDigits")?;
    let max_fd = option(ctx, opts, "maximumFractionDigits")?;
    let min_sd = option(ctx, opts, "minimumSignificantDigits")?;
    let max_sd = option(ctx, opts, "maximumSignificantDigits")?;
    let increment = option(ctx, opts, "roundingIncrement")?;
    let increment = number_option(ctx, increment, 1, 5000)?.unwrap_or(1);
    if ![
        1, 2, 5, 10, 20, 25, 50, 100, 200, 250, 500, 1000, 2000, 2500, 5000,
    ]
    .contains(&increment)
    {
        return Err(ctx.throw_range_error("Invalid rounding increment"));
    }
    let mode = enum_option(
        ctx,
        opts,
        "roundingMode",
        RoundingMode::NAMES,
        RoundingMode::HalfExpand,
    )?;
    let mut priority = enum_option(
        ctx,
        opts,
        "roundingPriority",
        RoundingPriority::NAMES,
        RoundingPriority::Auto,
    )?;
    let strip_if_integer = enum_option(
        ctx,
        opts,
        "trailingZeroDisplay",
        &[("auto", false), ("stripIfInteger", true)],
        false,
    )?;
    if increment != 1 {
        max_default = min_default;
    }
    let need_significant =
        priority != RoundingPriority::Auto || min_sd.is_some() || max_sd.is_some();
    let need_fraction = priority != RoundingPriority::Auto
        || !need_significant && (!compact || min_fd.is_some() || max_fd.is_some());
    let mut significant = if need_significant {
        let min = number_option(ctx, min_sd, 1, 21)?.unwrap_or(1);
        let max = number_option(ctx, max_sd, min, 21)?.unwrap_or(21);
        Some((min as u8, max as u8))
    } else {
        None
    };
    let mut fraction = if need_fraction {
        let min = number_option(ctx, min_fd, 0, 100)?.map(|n| n as u8);
        let max = number_option(ctx, max_fd, 0, 100)?.map(|n| n as u8);
        if min.zip(max).is_some_and(|(a, b)| a > b) {
            return Err(ctx.throw_range_error("Minimum fraction digits exceed maximum"));
        }
        Some((
            min.unwrap_or(min_default.min(max.unwrap_or(u8::MAX))),
            max.unwrap_or(max_default.max(min.unwrap_or(0))),
        ))
    } else {
        None
    };
    if fraction.is_none() && significant.is_none() {
        fraction = Some((0, 0));
        significant = Some((1, 2));
        priority = RoundingPriority::More;
    }
    if increment != 1 {
        if significant.is_some() {
            return Err(ctx.throw_type_error("Rounding increments require fraction digits"));
        }
        if fraction.is_some_and(|(min, max)| min != max) {
            return Err(ctx.throw_range_error("Rounding increments require equal fraction limits"));
        }
    }
    Ok(DigitOptions {
        min_integer,
        fraction,
        significant,
        increment,
        mode,
        priority,
        strip_if_integer,
    })
}

fn grouping_option<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    opts: Option<Handle<'s>>,
    default: Grouping,
) -> JsResult<Grouping> {
    let Some(value) = option(ctx, opts, "useGrouping")? else {
        return Ok(default);
    };
    if ctx.get(value) == Value::bool(true) {
        return Ok(Grouping::Always);
    }
    if !convert::to_boolean_value(ctx.heap(), ctx.get(value)) {
        return Ok(Grouping::Never);
    }
    let value = convert::to_string(ctx, value)?;
    let ValueKind::String(id) = ctx.get(value).decode() else {
        unreachable!()
    };
    let eq = |s: &str| ctx.heap().string_units(id).eq(s.bytes().map(u16::from));
    if eq("true") || eq("false") {
        return Ok(default);
    }
    Grouping::NAMES
        .iter()
        .find(|(name, _)| eq(name))
        .map(|&(_, grouping)| grouping)
        .ok_or_else(|| ctx.throw_range_error("Invalid grouping option"))
}

fn data(ctx: &ExecCtx<'_, '_>, value: Value) -> Option<(ObjId, NumberFormatData)> {
    let id = value.as_object()?;
    if let ObjectData::NumberFormat(data) = &ctx.heap().object(id).data {
        Some((id, ***data))
    } else {
        None
    }
}

fn receiver<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    legacy: bool,
) -> JsResult<(ObjId, NumberFormatData)> {
    if let Some(data) = data(ctx, ctx.get(this)) {
        return Ok(data);
    }
    if legacy {
        let constructor = ctx.intrinsic(family::NUMBER_FORMAT_CTOR)?;
        let constructor = ctx.root(Value::object(constructor))?;
        if super::super::core::ordinary_has_instance(ctx, constructor, this)? == Value::bool(true) {
            let key = legacy_symbol(ctx)?;
            let value = property::get_property(ctx, this, key)?;
            if let Some(data) = data(ctx, value) {
                return Ok(data);
            }
        }
    }
    Err(ctx.throw_type_error("Incompatible Intl.NumberFormat receiver"))
}

fn format_getter<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>, _: Args<'s>) -> JsResult<Value> {
    let (id, data) = receiver(ctx, this, true)?;
    if let Some(bound) = data.bound {
        return Ok(Value::object(bound));
    }
    let value = Value::object(id);
    ctx.root(value)?;
    let native =
        super::super::make_native_fn(ctx, family::native_id(&NUMBER_BOUND, 0), "", 1, false)?;
    let target = ctx.object_id(native)?;
    let prototype = ctx.realm().function_proto;
    let bound = ctx.allocate(|rt| {
        let heap = &mut rt.heap;
        let payload = TrackedBox::new(
            &heap.ledger,
            BoundFunctionData {
                target,
                this_value: value,
                args: TrackedVec::new(),
            },
        )?;
        heap.insert_object(
            Some(prototype),
            ObjectFlags::EXTENSIBLE,
            ObjectKind::BoundFunction(payload),
        )
    })?;
    let handle = ctx.root(Value::object(bound))?;
    let length = ctx.root(Value::int32(1))?;
    let name = ctx.new_string("")?;
    super::super::define_data(
        ctx,
        handle,
        PropKey::atom(Atom::LENGTH),
        length,
        PropFlags::CONFIGURABLE,
    )?;
    super::super::define_data(
        ctx,
        handle,
        PropKey::atom(Atom::NAME),
        name,
        PropFlags::CONFIGURABLE,
    )?;
    let object = ctx.runtime.heap.objects.write(id).unwrap();
    let ObjectData::NumberFormat(data) = &mut object.data else {
        unreachable!()
    };
    data.bound = Some(bound);
    Ok(Value::object(bound))
}

pub(super) fn number_text(number: f64, buf: &mut [u8; 128]) -> &str {
    if number == 0.0 && number.is_sign_negative() {
        return "-0";
    }
    let length =
        sandbolt_dtoa::dtoa_into(buf, number, 10, 0, sandbolt_dtoa::DtoaOptions::default());
    std::str::from_utf8(&buf[..length]).unwrap()
}

fn ascii_input(ctx: &mut ExecCtx<'_, '_>, id: StrId) -> JsResult<Charged<String>> {
    let len = ctx.heap().string(id).len() as usize;
    let charge = Charge::new(ctx, len)?;
    let mut text = String::new();
    text.try_reserve_exact(len).map_err(|_| ctx.throw_oom())?;
    let runtime = &mut *ctx.runtime;
    let vm = &mut runtime.vm;
    for (i, code) in runtime.heap.string_units(id).enumerate() {
        if i.is_multiple_of(1024) && vm.interrupts.tick(1024) {
            ctx.take_exception();
            return Err(Abrupt::Interrupted);
        }
        text.push(if convert::space(code) {
            ' '
        } else if code < 128 {
            char::from(code as u8)
        } else {
            '\0'
        });
    }
    Ok(Charged(text, charge))
}

pub(super) fn with_value<'s, T>(
    ctx: &mut ExecCtx<'_, 's>,
    value: Value,
    run: impl FnOnce(&mut ExecCtx<'_, 's>, MathematicalValue<'_>) -> JsResult<T>,
) -> JsResult<T> {
    match value.decode() {
        ValueKind::ShortBigInt(_) | ValueKind::BigInt(_) => {
            ctx.root(value)?;
            let text = crate::vm::exec::numeric::bigint_text(ctx, value)?;
            ctx.root(text)?;
            let ValueKind::String(id) = text.decode() else {
                unreachable!()
            };
            let text = ascii_input(ctx, id)?;
            let _charge = format_charge(ctx, text.len())?;
            run(ctx, MathematicalValue::parse(&text, true))
        }
        ValueKind::String(id) => {
            ctx.root(value)?;
            let ascii = ascii_input(ctx, id)?;
            let text = ascii.trim_matches(' ');
            if let Some((radix, text)) = match text.as_bytes() {
                [b'0', b'x' | b'X', ..] => Some((16, &text[2..])),
                [b'0', b'o' | b'O', ..] => Some((8, &text[2..])),
                [b'0', b'b' | b'B', ..] => Some((2, &text[2..])),
                _ => None,
            } {
                if text.is_empty() {
                    return run(ctx, MathematicalValue::Nan);
                }
                for (i, ch) in text.bytes().enumerate() {
                    if i.is_multiple_of(1024) {
                        ctx.tick_interrupt(1024)?;
                    }
                    if !(char::from(ch)).is_digit(radix) {
                        return run(ctx, MathematicalValue::Nan);
                    }
                }
                let bigint = crate::vm::exec::numeric::parse_bigint(ctx, ascii.trim_matches(' '))?;
                ctx.root(bigint)?;
                let decimal = crate::vm::exec::numeric::bigint_text(ctx, bigint)?;
                ctx.root(decimal)?;
                let ValueKind::String(id) = decimal.decode() else {
                    unreachable!()
                };
                let decimal = ascii_input(ctx, id)?;
                let _charge = format_charge(ctx, decimal.len())?;
                return run(ctx, MathematicalValue::parse(&decimal, false));
            }
            let _charge = format_charge(ctx, text.len())?;
            run(ctx, MathematicalValue::parse(text, false))
        }
        _ => {
            let value = ctx.root(value)?;
            let number = convert::to_number(ctx, value)?;
            let mut buffer = [0; 128];
            let _charge = format_charge(ctx, 0)?;
            run(
                ctx,
                MathematicalValue::parse(number_text(number, &mut buffer), false),
            )
        }
    }
}

fn format_charge(ctx: &mut ExecCtx<'_, '_>, len: usize) -> JsResult<Charge> {
    // Two rounded coefficients and one shaped digit buffer can be live together.
    Charge::new(ctx, len.saturating_mul(12).saturating_add(4096))
}

pub(in crate::builtins) fn locale_string<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    value: Value,
    args: Args<'s>,
) -> JsResult<Value> {
    let data = read_options(ctx, args)?;
    render(ctx, data.format, value, false)
}

fn format_bound<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    let (_, data) = receiver(ctx, this, false)?;
    let value = primitive(ctx, args.get(0))?;
    render(ctx, data.format, value, false)
}

fn format_to_parts<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    let (_, data) = receiver(ctx, this, false)?;
    let value = primitive(ctx, args.get(0))?;
    render(ctx, data.format, value, true)
}

pub(super) fn primitive<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    value: Option<Handle<'s>>,
) -> JsResult<Value> {
    match value {
        Some(value) => convert::to_primitive(ctx, value, convert::PreferredType::Number),
        None => Ok(Value::UNDEFINED),
    }
}

pub(super) fn render(
    ctx: &mut ExecCtx<'_, '_>,
    format: NumberFormat,
    value: Value,
    parts: bool,
) -> JsResult<Value> {
    with_value(ctx, value, |ctx, value| {
        let mut output = Output::new(parts);
        format.format(&value, &mut output.sink(ctx))?;
        output.finish(ctx)
    })
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Span {
    pub kind: &'static str,
    pub end: usize,
    pub source: Option<&'static str>,
    pub unit: Option<&'static str>,
}

pub(super) struct Output {
    bytes: TrackedVec<u8>,
    spans: TrackedVec<Span>,
    parts: bool,
}

impl Output {
    pub(super) fn new(parts: bool) -> Self {
        Self {
            bytes: TrackedVec::new(),
            spans: TrackedVec::new(),
            parts,
        }
    }

    pub(super) fn text(&self) -> &str {
        std::str::from_utf8(&self.bytes).unwrap()
    }

    pub(super) fn literal(&mut self, ctx: &mut ExecCtx<'_, '_>, text: &str) -> JsResult<()> {
        self.emit(ctx, "literal", text, None, None)
    }

    pub(super) fn append(&mut self, ctx: &mut ExecCtx<'_, '_>, element: &Self) -> JsResult<()> {
        if !self.parts {
            return self.literal(ctx, element.text());
        }
        for (span, text) in element.fields() {
            self.emit(ctx, span.kind, text, span.source, span.unit)?;
        }
        Ok(())
    }

    pub(super) fn sink<'a, 'rt, 's>(
        &'a mut self,
        ctx: &'a mut ExecCtx<'rt, 's>,
    ) -> OutputSink<'a, 'rt, 's> {
        OutputSink {
            output: self,
            ctx,
            unit: None,
            source: None,
            capture_range: false,
        }
    }

    fn range_sink<'a, 'rt, 's>(
        &'a mut self,
        ctx: &'a mut ExecCtx<'rt, 's>,
    ) -> OutputSink<'a, 'rt, 's> {
        let mut sink = self.sink(ctx);
        sink.capture_range = true;
        sink
    }

    fn emit(
        &mut self,
        ctx: &mut ExecCtx<'_, '_>,
        kind: &'static str,
        text: &str,
        source: Option<&'static str>,
        unit: Option<&'static str>,
    ) -> JsResult<()> {
        if text.is_empty() {
            return Ok(());
        }
        ctx.allocate(|rt| {
            self.bytes
                .extend_from_slice(&rt.heap.ledger, text.as_bytes())
        })?;
        if self.parts {
            let end = self.bytes.len();
            if let Some(last) = self.spans.last_mut()
                && last.kind == kind
                && last.source == source
                && last.unit == unit
            {
                last.end = end;
            } else {
                ctx.allocate(|rt| {
                    self.spans.push(
                        &rt.heap.ledger,
                        Span {
                            kind,
                            end,
                            source,
                            unit,
                        },
                    )
                })?;
            }
        }
        Ok(())
    }

    pub(super) fn fields(&self) -> impl DoubleEndedIterator<Item = (Span, &str)> {
        self.spans.iter().enumerate().map(|(i, &span)| {
            let start = self.spans.get(i.wrapping_sub(1)).map_or(0, |s| s.end);
            (span, &self.text()[start..span.end])
        })
    }

    pub(super) fn finish(self, ctx: &mut ExecCtx<'_, '_>) -> JsResult<Value> {
        if !self.parts {
            let string = ctx.new_string(self.text())?;
            return Ok(ctx.get(string));
        }
        let array = ctx.new_array()?;
        let array = ctx.get(array);
        for (i, (span, text)) in self.fields().enumerate() {
            ctx.tick_interrupt(1)?;
            ctx.with_scope(|ctx| {
                let array = ctx.root(array)?;
                let item = ctx.new_object()?;
                define_text(ctx, item, "type", span.kind)?;
                define_text(ctx, item, "value", text)?;
                if let Some(source) = span.source {
                    define_text(ctx, item, "source", source)?;
                }
                if let Some(unit) = span.unit {
                    define_text(ctx, item, "unit", unit)?;
                }
                array_push(ctx, array, i as u32, item)
            })?;
        }
        Ok(array)
    }
}

pub(super) struct OutputSink<'a, 'rt, 's> {
    output: &'a mut Output,
    ctx: &'a mut ExecCtx<'rt, 's>,
    pub unit: Option<&'static str>,
    pub source: Option<&'static str>,
    capture_range: bool,
}

fn layer_name(layer: RangeLayer) -> Option<&'static str> {
    match layer {
        RangeLayer::Number => None,
        RangeLayer::Exponent => Some("exponent"),
        RangeLayer::Affix => Some("affix"),
        RangeLayer::Unit => Some("unit"),
    }
}

impl Sink for OutputSink<'_, '_, '_> {
    type Error = Abrupt;
    fn part(&mut self, kind: &'static str, value: &str) -> JsResult<()> {
        self.output
            .emit(self.ctx, kind, value, self.source, self.unit)
    }
    fn poll(&mut self) -> JsResult<()> {
        self.ctx.tick_interrupt(1024)
    }
    fn range_layer(&mut self, layer: RangeLayer) {
        // Endpoint buffers record render layers in the source slot. The
        // assembled output assigns the ECMA-402 range sources.
        if self.capture_range {
            self.source = layer_name(layer);
        }
    }
}

struct RangeLayers {
    inside_unit: (usize, usize),
    body: (usize, usize),
    exponent: bool,
}

impl RangeLayers {
    fn of(output: &Output) -> Self {
        let take = |(start, end): (usize, usize), layer| {
            let spans = &output.spans[start..end];
            let layer = layer_name(layer);
            let head = spans.iter().take_while(|p| p.source == layer).count();
            let tail = spans[head..]
                .iter()
                .rev()
                .take_while(|p| p.source == layer)
                .count();
            (start + head, end - tail)
        };
        let inside_unit = take((0, output.spans.len()), RangeLayer::Unit);
        let body = take(inside_unit, RangeLayer::Affix);
        Self {
            inside_unit,
            body,
            exponent: output
                .spans
                .iter()
                .any(|span| span.source == layer_name(RangeLayer::Exponent)),
        }
    }
}

fn assemble_range(
    ctx: &mut ExecCtx<'_, '_>,
    format: NumberFormat,
    first: &Output,
    second: &Output,
    result: &mut Output,
) -> JsResult<()> {
    let a = RangeLayers::of(first);
    let b = RangeLayers::of(second);
    let same = |a: (usize, usize), b: (usize, usize)| {
        let (a_start, a_end) = a;
        let (b_start, b_end) = b;
        first
            .fields()
            .take(a_start)
            .map(|(p, s)| (p.kind, s))
            .eq(second.fields().take(b_start).map(|(p, s)| (p.kind, s)))
            && first
                .fields()
                .skip(a_end)
                .map(|(p, s)| (p.kind, s))
                .eq(second.fields().skip(b_end).map(|(p, s)| (p.kind, s)))
    };
    let share_unit = same(a.inside_unit, b.inside_unit);
    let affix = || {
        first
            .fields()
            .take(a.body.0)
            .skip(a.inside_unit.0)
            .chain(first.fields().take(a.inside_unit.1).skip(a.body.1))
    };
    let share_affix = share_unit
        && same(a.body, b.body)
        && affix().map(|(_, text)| text.chars().count()).sum::<usize>() > 1;
    let bounds = if share_affix {
        [a.body, b.body]
    } else if share_unit {
        [a.inside_unit, b.inside_unit]
    } else {
        [(0, first.spans.len()), (0, second.spans.len())]
    };
    let spaced = a.exponent
        || !share_affix && affix().next().is_some()
        || !share_unit && a.inside_unit != (0, first.spans.len());
    let shared = Some("shared");
    for (span, text) in first.fields().take(bounds[0].0) {
        result.emit(ctx, span.kind, text, shared, None)?;
    }
    let mut seen = 0;
    let mut status = Ok(());
    format.for_each_range_token(|arg, literal| {
        if status.is_err() {
            return;
        }
        status = (|| {
            if let Some(end) = arg {
                seen += 1;
                let input = if end { second } else { first };
                let (start, stop) = bounds[usize::from(end)];
                let source = Some(if end { "endRange" } else { "startRange" });
                for (span, text) in input.fields().take(stop).skip(start) {
                    result.emit(ctx, span.kind, text, source, None)?;
                }
            } else {
                let pad = spaced && seen == 1;
                if pad && !literal.starts_with(char::is_whitespace) {
                    result.emit(ctx, "literal", " ", shared, None)?;
                }
                result.emit(ctx, "literal", literal, shared, None)?;
                if pad && !literal.ends_with(char::is_whitespace) {
                    result.emit(ctx, "literal", " ", shared, None)?;
                }
            }
            Ok(())
        })();
    });
    status?;
    for (span, text) in first.fields().skip(bounds[0].1) {
        result.emit(ctx, span.kind, text, shared, None)?;
    }
    Ok(())
}

fn format_range<'s, const PARTS: bool>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    let (_, data) = receiver(ctx, this, false)?;
    let format = data.format;
    let arg = |i| args.get(i);
    if [arg(0), arg(1)]
        .into_iter()
        .any(|a| a.is_none_or(|a| ctx.get(a) == Value::UNDEFINED))
    {
        return Err(ctx.throw_type_error("Number ranges require two values"));
    }
    let start = primitive(ctx, arg(0))?;
    with_value(ctx, start, |ctx, start| {
        let end = primitive(ctx, arg(1))?;
        with_value(ctx, end, |ctx, end| {
            if matches!(start, MathematicalValue::Nan) || matches!(end, MathematicalValue::Nan) {
                return Err(ctx.throw_range_error("Number ranges cannot include NaN"));
            }
            let mut first = Output::new(true);
            let mut second = Output::new(true);
            format.format(&start, &mut first.range_sink(ctx))?;
            format.format(&end, &mut second.range_sink(ctx))?;
            let mut result = Output::new(PARTS);
            if first.text() == second.text() {
                let mut sink = result.sink(ctx);
                sink.source = Some("shared");
                format.format_approximate(&start, &mut sink)?;
            } else {
                if let Some(category) =
                    format.range_plural(&start, &end, || ctx.tick_interrupt(1024))?
                {
                    first = Output::new(true);
                    second = Output::new(true);
                    format.format_with_range_plural(
                        &start,
                        category,
                        &mut first.range_sink(ctx),
                    )?;
                    format.format_with_range_plural(&end, category, &mut second.range_sink(ctx))?;
                }
                assemble_range(ctx, format, &first, &second, &mut result)?;
            }
            result.finish(ctx)
        })
    })
}

#[cfg(test)]
#[test]
fn currency_can_have_its_own_decimal_and_grouping_symbols() {
    use crate::api::{EvalOptions, JsEngine};
    let mut engine = JsEngine::new(crate::EngineLimits::default()).unwrap();
    let actual = engine
        .eval_to_string(
            r#"
        const f = new Intl.NumberFormat('pt-PT', {style:'currency', currency:'PTE'});
        [f.formatToParts(5000000), f.formatRangeToParts(1,5)].map(parts =>
            parts.filter(p => p.type === 'decimal' || p.type === 'group').map(p => p.value).join('')
        ).join('|')
    "#,
            EvalOptions::default(),
        )
        .unwrap();
    assert_eq!(actual, ",,$|$$");
}

#[cfg(test)]
#[test]
fn number_ranges_share_whole_affixes_and_select_the_range_plural() {
    use crate::api::{EvalOptions, JsEngine};
    let mut engine = JsEngine::new(crate::EngineLimits::default()).unwrap();
    let actual = engine.eval_to_string(r#"
        const metres = new Intl.NumberFormat('en', {style:'unit', unit:'meter', unitDisplay:'long'});
        const fahrenheit = new Intl.NumberFormat('zh-Hant', {style:'unit', unit:'fahrenheit', unitDisplay:'long'});
        const francs = new Intl.NumberFormat('de-CH', {style:'currency', currency:'CHF'});
        const scientific = new Intl.NumberFormat('en', {notation:'scientific'});
        const percent = new Intl.NumberFormat('en', {style:'percent'});
        const signs = new Intl.NumberFormat('de-CH');
        [metres.formatRange(1,5), fahrenheit.formatRange(1,5), fahrenheit.formatRange(1,1),
         francs.formatRange(1,5), francs.formatRange(1,1), scientific.formatRange(1,5),
         percent.formatRange(1,5), signs.formatRange(2,-3)].join('|')
    "#, EvalOptions::default()).unwrap();
    assert_eq!(
        actual,
        "1–5 meters|華氏 1-5 度|華氏 ~1 度|CHF\u{a0}1.00–5.00|CHF≈1.00|1E0 – 5E0|100% – 500%|2–-3"
    );
}

pub(super) fn define_text<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    obj: Handle<'s>,
    key: &str,
    text: &str,
) -> JsResult<()> {
    let value = ctx.new_string(text)?;
    define(ctx, obj, key, value)
}

fn define_number<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    obj: Handle<'s>,
    key: &str,
    n: impl Into<i32>,
) -> JsResult<()> {
    let value = ctx.root(Value::int32(n.into()))?;
    define(ctx, obj, key, value)
}

pub(super) fn define_digits<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    obj: Handle<'s>,
    digits: DigitOptions,
) -> JsResult<()> {
    define_number(ctx, obj, "minimumIntegerDigits", digits.min_integer)?;
    if let Some((min, max)) = digits.fraction {
        define_number(ctx, obj, "minimumFractionDigits", min)?;
        define_number(ctx, obj, "maximumFractionDigits", max)?;
    }
    if let Some((min, max)) = digits.significant {
        define_number(ctx, obj, "minimumSignificantDigits", min)?;
        define_number(ctx, obj, "maximumSignificantDigits", max)?;
    }
    Ok(())
}

pub(super) fn define_rounding<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    obj: Handle<'s>,
    digits: DigitOptions,
) -> JsResult<()> {
    define_number(ctx, obj, "roundingIncrement", digits.increment)?;
    define_text(ctx, obj, "roundingMode", digits.mode.name())?;
    define_text(ctx, obj, "roundingPriority", digits.priority.name())?;
    define_text(
        ctx,
        obj,
        "trailingZeroDisplay",
        if digits.strip_if_integer {
            "stripIfInteger"
        } else {
            "auto"
        },
    )
}

fn resolved_options<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    _: Args<'s>,
) -> JsResult<Value> {
    let (_, data) = receiver(ctx, this, true)?;
    let format = data.format;
    let object = ctx.new_object()?;
    let locale = resolved_locale(ctx, format.locale, format.system, data.locale_extension)?;
    define(ctx, object, "locale", locale)?;
    define_text(ctx, object, "numberingSystem", format.system.name())?;
    define_text(ctx, object, "style", format.style.name())?;
    match format.style {
        Style::Currency {
            code,
            display,
            accounting,
        } => {
            define_text(ctx, object, "currency", std::str::from_utf8(&code).unwrap())?;
            define_text(ctx, object, "currencyDisplay", display.name())?;
            define_text(
                ctx,
                object,
                "currencySign",
                if accounting { "accounting" } else { "standard" },
            )?;
        }
        Style::Unit { unit, width } => {
            let _charge = Charge::new(ctx, 64)?;
            let mut name = String::with_capacity(64);
            unit.write_name(&mut name);
            define_text(ctx, object, "unit", &name)?;
            define_text(ctx, object, "unitDisplay", width.name())?;
        }
        _ => {}
    }
    define_digits(ctx, object, format.digits)?;
    if format.grouping == Grouping::Never {
        let value = ctx.root(Value::bool(false))?;
        define(ctx, object, "useGrouping", value)?;
    } else {
        define_text(ctx, object, "useGrouping", format.grouping.name())?;
    }
    define_text(ctx, object, "notation", format.notation.name())?;
    if format.notation == Notation::Compact {
        define_text(ctx, object, "compactDisplay", format.compact_display.name())?;
    }
    define_text(ctx, object, "signDisplay", format.sign.name())?;
    define_rounding(ctx, object, format.digits)?;
    Ok(ctx.get(object))
}
