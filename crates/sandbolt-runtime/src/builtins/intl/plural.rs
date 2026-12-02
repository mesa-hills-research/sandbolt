use sandbolt_intl::decimal::{DigitOptions, MathematicalValue};
use sandbolt_intl::number::{Notation, NumberFormat, Width};
use sandbolt_intl::plural::{Category, PluralLocale};

use super::number::{
    define_digits, define_rounding, define_text, digit_options, primitive, supported_locales_with,
    with_value,
};
use super::*;

#[derive(Clone, Copy, Debug)]
pub struct PluralRulesData {
    locale: PluralLocale,
    ordinal: bool,
    notation: Notation,
    width: Width,
    digits: DigitOptions,
}

impl crate::gc::Trace for PluralRulesData {
    fn trace(&self, _: &crate::gc::Tracer<'_>) {}
}

pub(in crate::builtins) static PLURAL_RULES: [Native; 4] = [
    Native::constructor("PluralRules", 0, construct),
    Native::method("select", 1, select),
    Native::method("selectRange", 2, select_range),
    Native::method("resolvedOptions", 0, resolved_options),
];

pub(in crate::builtins) static PLURAL_STATICS: [Native; 1] =
    [Native::method("supportedLocalesOf", 1, supported_locales)];

fn construct<'s>(ctx: &mut ExecCtx<'_, 's>, _: Handle<'s>, args: Args<'s>) -> JsResult<Value> {
    let target = ctx
        .new_target()
        .ok_or_else(|| ctx.throw_type_error("Intl.PluralRules requires new"))?;
    let object = new_object(ctx, Some(target), family::PLURAL_RULES_PROTO)?;
    let names = locale_list(ctx, args.get(0))?;
    let opts = options(ctx, args.get(1), true)?;
    matcher(ctx, opts)?;
    let locale = resolve_locale(ctx, &names, PluralLocale::lookup, || {
        PluralLocale::Number(sandbolt_intl::number::NumberLocale::fallback())
    })?;
    let ordinal = enum_option(
        ctx,
        opts,
        "type",
        &[("cardinal", false), ("ordinal", true)],
        false,
    )?;
    let notation = enum_option(ctx, opts, "notation", Notation::NAMES, Notation::Standard)?;
    let width = enum_option(
        ctx,
        opts,
        "compactDisplay",
        &Width::NAMES[..2],
        Width::Short,
    )?;
    let digits = digit_options(ctx, opts, 0, 3, notation == Notation::Compact)?;
    initialize(
        ctx,
        object,
        PluralRulesData {
            locale,
            ordinal,
            notation,
            width,
            digits,
        },
        ObjectKind::PluralRules,
    )
}

fn supported_locales<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    _: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    supported_locales_with(ctx, args, PluralLocale::lookup)
}

fn receiver<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>) -> JsResult<PluralRulesData> {
    if let Some(id) = ctx.get(this).as_object()
        && let ObjectData::PluralRules(data) = &ctx.heap().object(id).data
    {
        return Ok(***data);
    }
    Err(ctx.throw_type_error("Incompatible Intl.PluralRules receiver"))
}

impl PluralRulesData {
    fn formatter(self) -> NumberFormat {
        let locale = self.locale.number_locale();
        NumberFormat {
            notation: self.notation,
            digits: self.digits,
            compact_display: self.width,
            ..NumberFormat::new(locale, locale.numbering_system())
        }
    }

    fn exponent(self, exponent: i64) -> i64 {
        if self.notation == Notation::Compact {
            exponent
        } else {
            0
        }
    }
}

fn select<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>, args: Args<'s>) -> JsResult<Value> {
    let data = receiver(ctx, this)?;
    let value = primitive(ctx, args.get(0))?;
    let category = with_value(ctx, value, |ctx, value| {
        data.formatter().with_rounded(
            &value,
            ctx,
            |ctx| ctx.tick_interrupt(1024),
            |_, _, exponent, rounded| {
                Ok(rounded.map_or(Category::Other, |r| {
                    data.locale
                        .rules(data.ordinal)
                        .select(r, data.exponent(exponent))
                }))
            },
        )
    })?;
    let result = ctx.new_string(category.name())?;
    Ok(ctx.get(result))
}

fn select_range<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    let data = receiver(ctx, this)?;
    let start = args.get(0).filter(|v| ctx.get(*v) != Value::UNDEFINED);
    let end = args.get(1).filter(|v| ctx.get(*v) != Value::UNDEFINED);
    if start.is_none() || end.is_none() {
        return Err(ctx.throw_type_error("Plural ranges require two values"));
    }
    let start = primitive(ctx, start)?;
    let category = with_value(ctx, start, |ctx, start| {
        let end = primitive(ctx, end)?;
        with_value(ctx, end, |ctx, end| {
            if matches!(start, MathematicalValue::Nan) || matches!(end, MathematicalValue::Nan) {
                return Err(ctx.throw_range_error("Plural ranges cannot include NaN"));
            }
            let format = data.formatter();
            let rules = data.locale.rules(data.ordinal);
            let poll = |ctx: &mut ExecCtx<'_, '_>| ctx.tick_interrupt(1024);
            format.with_rounded(&start, ctx, poll, |ctx, _, a_exp, a| {
                format.with_rounded(&end, ctx, poll, |_, _, b_exp, b| {
                    let a_result =
                        a.map_or(Category::Other, |r| rules.select(r, data.exponent(a_exp)));
                    let b_result =
                        b.map_or(Category::Other, |r| rules.select(r, data.exponent(b_exp)));
                    if a.zip(b).is_some_and(|(a, b)| {
                        a_exp == b_exp
                            && a.fraction_len == b.fraction_len
                            && a.decimal.negative == b.decimal.negative
                            && a.decimal.cmp_abs(&b.decimal).is_eq()
                    }) {
                        return Ok(a_result);
                    }
                    Ok(rules.range(a_result, b_result))
                })
            })
        })
    })?;
    let result = ctx.new_string(category.name())?;
    Ok(ctx.get(result))
}

#[cfg(test)]
#[test]
fn plural_categories_use_the_displayed_decimal() {
    use crate::api::{EvalOptions, JsEngine};
    let mut engine = JsEngine::new(crate::EngineLimits::default()).unwrap();
    let result = engine.eval_to_string(r#"
        const p = new Intl.PluralRules('ru');
        const r = new Intl.PluralRules('en', {maximumFractionDigits: 0});
        const c = new Intl.PluralRules('fr', {notation: 'compact'});
        const n = new Intl.NumberFormat('fr', {notation: 'compact', compactDisplay: 'long'});
        [p.select('1234567890123456789012345678901232'), r.selectRange(0.99, 1.01), c.select(1500000),
         n.format(1000), n.format(1500000)].join('|')
    "#, EvalOptions::default()).unwrap();
    assert_eq!(result, "few|one|many|mille|1,5 million");
}

fn resolved_options<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    _: Args<'s>,
) -> JsResult<Value> {
    let data = receiver(ctx, this)?;
    let object = ctx.new_object()?;
    define_text(ctx, object, "locale", data.locale.name())?;
    define_text(
        ctx,
        object,
        "type",
        if data.ordinal { "ordinal" } else { "cardinal" },
    )?;
    define_text(ctx, object, "notation", data.notation.name())?;
    if data.notation == Notation::Compact {
        define_text(ctx, object, "compactDisplay", data.width.name())?;
    }
    define_digits(ctx, object, data.digits)?;
    let categories = string_array(
        ctx,
        data.locale
            .rules(data.ordinal)
            .categories()
            .map(Category::name),
    )?;
    define(ctx, object, "pluralCategories", categories)?;
    define_rounding(ctx, object, data.digits)?;
    Ok(ctx.get(object))
}
