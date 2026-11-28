use sandbolt_intl::collation::{
    CaseFirst, Collation, CollationLocale, Point, Sensitivity, Workspace, prepare,
};

use super::*;
use crate::ledger::AllocError;
use crate::value::Abrupt;

#[derive(Clone, Copy, Debug)]
pub struct CollatorData {
    locale: StrId,
    collation: &'static str,
    usage: Usage,
    settings: Collation,
    compare: Option<ObjId>,
}

impl crate::gc::Trace for CollatorData {
    fn trace(&self, tracer: &crate::gc::Tracer<'_>) {
        self.locale.trace(tracer);
        self.compare.trace(tracer);
    }
}

pub(in crate::builtins) static COLLATOR: [Native; 3] = [
    Native::constructor("Collator", 0, construct),
    Native::getter("compare", compare_getter),
    Native::method("resolvedOptions", 0, resolved_options),
];

pub(in crate::builtins) static COLLATOR_STATICS: [Native; 1] =
    [Native::method("supportedLocalesOf", 1, supported_locales)];

pub(in crate::builtins) static COLLATOR_COMPARE: [Native; 1] =
    [Native::method("", 2, compare_bound)];

#[derive(Clone, Copy, Debug)]
enum Usage {
    Sort,
    Search,
}

const USAGE: &[(&str, Usage)] = &[("sort", Usage::Sort), ("search", Usage::Search)];
const SENSITIVITY: &[(&str, Sensitivity)] = &[
    ("base", Sensitivity::Base),
    ("accent", Sensitivity::Accent),
    ("case", Sensitivity::Case),
    ("variant", Sensitivity::Variant),
];
const CASE_FIRST: [(&str, CaseFirst); 3] = [
    ("false", CaseFirst::Off),
    ("upper", CaseFirst::Upper),
    ("lower", CaseFirst::Lower),
];

struct Resolved {
    locale: CollationLocale,
    collation: &'static str,
    usage: Usage,
    settings: Collation,
    co: Option<&'static str>,
    kn: Option<&'static str>,
    kf: Option<&'static str>,
}

fn resolve<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    locales: Option<Handle<'s>>,
    opts: Option<Handle<'s>>,
) -> JsResult<Resolved> {
    let names = locale_list(ctx, locales)?;
    let opts = options(ctx, opts, true)?;
    let usage = enum_option(ctx, opts, "usage", USAGE, Usage::Sort)?;
    let search = matches!(usage, Usage::Search);
    matcher(ctx, opts)?;
    let mut co = option_text(ctx, opts, "collation")?;
    if let Some(value) = &mut co {
        if !value.split('-').all(|part| {
            (3..=8).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_alphanumeric())
        }) {
            return Err(ctx.throw_range_error("Invalid Intl collation"));
        }
        value.0.make_ascii_lowercase();
    }
    let numeric = option(ctx, opts, "numeric")?.map(|h| convert::to_boolean(ctx, h));
    let case_first = enum_option(
        ctx,
        opts,
        "caseFirst",
        &CASE_FIRST.map(|(name, val)| (name, Some(val))),
        None,
    )?;

    let (locale, extension_co, extension_kn, extension_kf) = resolve_locale(
        ctx,
        &names,
        |locale| {
            let found = CollationLocale::lookup(locale)?;
            let co = if search {
                None
            } else {
                locale.keyword("co").and_then(|name| found.collation(name))
            };
            let kn = match locale.keyword("kn") {
                Some("") => Some(("true", true)),
                Some("false") => Some(("false", false)),
                _ => None,
            };
            let kf = locale
                .keyword("kf")
                .and_then(|value| CASE_FIRST.iter().copied().find(|(name, _)| *name == value));
            Some((found, co, kn, kf))
        },
        || (CollationLocale::fallback(), None, None, None),
    )?;
    let extension_collation = extension_co.map(|(name, _)| name);
    let supported_co = co.as_ref().and_then(|name| locale.collation(name));
    let mut kept_co = extension_collation;
    let (collation, tailoring) = if search {
        ("default", locale.default_collation(true))
    } else if let Some(selected) = supported_co {
        kept_co = extension_collation.filter(|&name| selected.0 == name);
        selected
    } else if co
        .as_ref()
        .is_some_and(|name| matches!(name.as_str(), "search" | "standard"))
    {
        kept_co = None;
        ("default", locale.default_collation(false))
    } else {
        extension_co.unwrap_or_else(|| ("default", locale.default_collation(false)))
    };
    let numeric_key = extension_kn.filter(|(_, ext)| numeric.is_none_or(|opt| opt == *ext));
    let case_key = extension_kf.filter(|(_, ext)| case_first.is_none_or(|opt| opt == *ext));
    let numeric = numeric.or(extension_kn.map(|(_, v)| v)).unwrap_or(false);
    let case_first = case_first
        .or(extension_kf.map(|(_, v)| v))
        .unwrap_or_else(|| {
            if tailoring.upper_first() {
                CaseFirst::Upper
            } else {
                CaseFirst::Off
            }
        });
    let sensitivity = enum_option(ctx, opts, "sensitivity", SENSITIVITY, Sensitivity::Variant)?;
    let ignore_punctuation = option(ctx, opts, "ignorePunctuation")?.map_or_else(
        || tailoring.ignores_punctuation(),
        |h| convert::to_boolean(ctx, h),
    );
    Ok(Resolved {
        locale,
        collation,
        usage,
        settings: Collation {
            tailoring,
            sensitivity,
            case_first,
            ignore_punctuation,
            numeric,
        },
        co: kept_co,
        kn: numeric_key.map(|(name, _)| name),
        kf: case_key.map(|(name, _)| name),
    })
}

fn construct<'s>(ctx: &mut ExecCtx<'_, 's>, _: Handle<'s>, args: Args<'s>) -> JsResult<Value> {
    let target = ctx.new_target();
    let object = new_object(ctx, target, family::COLLATOR_PROTO)?;
    let data = resolve(ctx, args.get(0), args.get(1))?;
    let name = data.locale.name();
    let _charge = scratch(ctx, name.len())?;
    let mut locale = Locale::parse(name).expect("generated collation locale");
    for (key, value) in [("co", data.co), ("kf", data.kf), ("kn", data.kn)] {
        if let Some(value) = value {
            locale
                .set_keyword(key, value)
                .expect("resolved collation keyword");
        }
    }
    let tag = ctx.new_string(&locale.to_string())?;
    let ValueKind::String(locale) = ctx.get(tag).decode() else {
        unreachable!()
    };
    initialize(
        ctx,
        object,
        CollatorData {
            locale,
            usage: data.usage,
            collation: data.collation,
            settings: data.settings,
            compare: None,
        },
        ObjectData::Collator,
    )
}

fn supported_locales<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    _: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    let names = locale_list(ctx, args.get(0))?;
    let opts = options(ctx, args.get(1), true)?;
    matcher(ctx, opts)?;
    let array = ctx.new_array()?;
    let output = ctx.get(array);
    let mut index = 0;
    for name in names.iter() {
        if match_name(ctx, name, CollationLocale::lookup)?.is_some() {
            ctx.with_scope(|ctx| {
                let array = ctx.root(output)?;
                let name = ctx.new_string(name)?;
                array_push(ctx, array, index, name)
            })?;
            index += 1;
        }
    }
    Ok(output)
}

fn receiver<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>) -> JsResult<(ObjId, CollatorData)> {
    if let Some(id) = ctx.get(this).as_object()
        && let ObjectData::Collator(data) = &ctx.heap().object(id).data
    {
        return Ok((id, **data));
    }
    Err(ctx.throw_type_error("Incompatible Intl.Collator receiver"))
}

fn compare_getter<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>, _: Args<'s>) -> JsResult<Value> {
    let (id, data) = receiver(ctx, this)?;
    if let Some(cached) = data.compare {
        return Ok(Value::object(cached));
    }
    let native = ctx.new_native(family::native_id(&COLLATOR_COMPARE, 0), false)?;
    let bound = ctx.bind_function(native, this, Args::empty())?;
    super::super::set_fn_metadata(ctx, bound, "", 2)?;
    let function = ctx.object_id(bound)?;
    let object = ctx.runtime.heap.objects.write(id).unwrap();
    let ObjectData::Collator(data) = &mut object.data else {
        unreachable!()
    };
    data.compare = Some(function);
    Ok(Value::object(function))
}

fn compare_bound<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    let (_, collator) = receiver(ctx, this)?;
    let left = argument_string(ctx, args.get(0))?;
    let right = argument_string(ctx, args.get(1))?;
    compare(ctx, collator.settings, left, right)
}

pub(in crate::builtins) fn locale_compare<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    receiver: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    let left = string_id(ctx, receiver);
    let right = argument_string(ctx, args.get(0))?;
    let collator = resolve(ctx, args.get(1), args.get(2))?;
    compare(ctx, collator.settings, left, right)
}

fn argument_string<'s>(ctx: &mut ExecCtx<'_, 's>, arg: Option<Handle<'s>>) -> JsResult<StrId> {
    let value = match arg {
        Some(arg) => arg,
        None => ctx.root(Value::UNDEFINED)?,
    };
    let value = convert::to_string(ctx, value)?;
    Ok(string_id(ctx, value))
}

fn string_id<'s>(ctx: &ExecCtx<'_, 's>, value: Handle<'s>) -> StrId {
    let ValueKind::String(id) = ctx.get(value).decode() else {
        unreachable!()
    };
    id
}

enum CompareError {
    Interrupted,
    Allocation(AllocError),
}

struct Scratch<'a, T> {
    values: TrackedVec<T>,
    ledger: &'a HeapLedger,
}

impl<'a, T> Scratch<'a, T> {
    fn new(ledger: &'a HeapLedger) -> Self {
        Self {
            values: TrackedVec::new(),
            ledger,
        }
    }
}

impl<T> Workspace<T> for Scratch<'_, T> {
    type Error = CompareError;

    fn push(&mut self, item: T) -> Result<(), Self::Error> {
        self.values
            .try_reserve(self.ledger, 1)
            .map_err(CompareError::Allocation)?;
        self.values.push_reserved(item);
        Ok(())
    }

    fn clear(&mut self) {
        self.values.clear();
    }

    fn slice(&mut self) -> &mut [T] {
        &mut self.values
    }
}

fn compare(ctx: &mut ExecCtx<'_, '_>, settings: Collation, a: StrId, b: StrId) -> JsResult<Value> {
    if a == b {
        return Ok(Value::int32(0));
    }
    let result = ctx.allocate(|runtime| {
        let heap = &runtime.heap;
        let vm = &mut runtime.vm;
        let mut poll = || {
            if vm.interrupt_handler.as_mut().is_some_and(|stop| stop()) {
                Err(CompareError::Interrupted)
            } else {
                Ok(())
            }
        };
        let operation = (|| {
            let mut scratch = Scratch::<Point>::new(&heap.ledger);
            let mut left = Scratch::new(&heap.ledger);
            let mut right = Scratch::new(&heap.ledger);
            prepare(heap.string_units(a), &mut left, &mut scratch, &mut poll)?;
            prepare(heap.string_units(b), &mut right, &mut scratch, &mut poll)?;
            drop(scratch);
            let mut backwards = [Scratch::new(&heap.ledger), Scratch::new(&heap.ledger)];
            settings.compare(left.slice(), right.slice(), &mut backwards, &mut poll)
        })();
        match operation {
            Ok(order) => Ok(Some(order)),
            Err(CompareError::Interrupted) => Ok(None),
            Err(CompareError::Allocation(error)) => Err(error),
        }
    })?;
    match result {
        Some(order) => Ok(Value::int32(order as i32)),
        None => {
            ctx.take_exception();
            Err(Abrupt::Interrupted)
        }
    }
}

fn resolved_options<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    _: Args<'s>,
) -> JsResult<Value> {
    let (_, data) = receiver(ctx, this)?;
    let output = ctx.new_object()?;
    let locale = ctx.root(Value::string(data.locale))?;
    define(ctx, output, "locale", locale)?;
    let settings = data.settings;
    let usage = match data.usage {
        Usage::Sort => "sort",
        Usage::Search => "search",
    };
    let sensitivity = SENSITIVITY
        .iter()
        .find(|(_, kind)| *kind == settings.sensitivity)
        .unwrap()
        .0;
    let case_first = CASE_FIRST
        .iter()
        .find(|(_, kind)| *kind == settings.case_first)
        .unwrap()
        .0;
    for (key, text) in [("usage", usage), ("sensitivity", sensitivity)] {
        let text = ctx.new_string(text)?;
        define(ctx, output, key, text)?;
    }
    let ignore = ctx.root(Value::bool(settings.ignore_punctuation))?;
    define(ctx, output, "ignorePunctuation", ignore)?;
    let collation = ctx.new_string(data.collation)?;
    define(ctx, output, "collation", collation)?;
    let numeric = ctx.root(Value::bool(settings.numeric))?;
    define(ctx, output, "numeric", numeric)?;
    let case = ctx.new_string(case_first)?;
    define(ctx, output, "caseFirst", case)?;
    Ok(ctx.get(output))
}
