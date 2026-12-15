#[cfg(feature = "intl-collator")]
mod collator;
#[cfg(feature = "intl-datetime")]
pub(super) mod datetime;
#[cfg(feature = "intl-datetime")]
pub(crate) use datetime::LocalZoneNames;
#[cfg(feature = "intl-displaynames")]
mod display_names;
#[cfg(feature = "intl-number")]
pub(super) mod duration;
mod list;
mod locale;
#[cfg(feature = "intl-number")]
pub(in crate::builtins) mod number;
#[cfg(feature = "intl-number")]
mod plural;
#[cfg(feature = "intl-number")]
mod relative_time;
#[cfg(feature = "intl-segmenter")]
mod segment;
#[cfg(test)]
mod tests;
mod values;

use std::ops::Deref;

use sandbolt_intl::Locale;

use super::coll_weak::iterable::array_push;
use super::family::{self, Intrinsic, Native};
use crate::Runtime;
use crate::atom::PropKey;
use crate::ledger::{AllocResult, HeapLedger, TrackedBox, TrackedVec};
use crate::object::{ObjectData, ObjectFlags, ObjectKind};
use crate::ops::{convert, property};
use crate::root::{Args, ExecCtx, Handle};
use crate::shape::PropFlags;
use crate::symbol::WellKnown;
use crate::value::{JsResult, ObjId, StrId, Value, ValueKind};

#[cfg(feature = "intl-collator")]
pub(crate) use self::collator::CollatorData;
#[cfg(feature = "intl-collator")]
pub(super) use self::collator::{COLLATOR, COLLATOR_COMPARE, COLLATOR_STATICS, locale_compare};
#[cfg(feature = "intl-datetime")]
pub(crate) use self::datetime::DateTimeFormatData;
#[cfg(feature = "intl-datetime")]
pub(super) use self::datetime::{DATE_TIME_FORMAT, DATE_TIME_INTERNAL, DATE_TIME_STATICS};
#[cfg(feature = "intl-displaynames")]
pub(crate) use self::display_names::DisplayNamesData;
#[cfg(feature = "intl-displaynames")]
pub(super) use self::display_names::{DISPLAY_NAME_STATICS, DISPLAY_NAMES};
#[cfg(feature = "intl-number")]
pub(crate) use self::duration::DurationFormatData;
#[cfg(feature = "intl-number")]
pub(super) use self::duration::{DURATION_FORMAT, DURATION_STATICS};
pub(crate) use self::list::ListFormatData;
pub(super) use self::list::{LIST_FORMAT, LIST_STATICS};
pub(super) use self::locale::LOCALE;
pub(crate) use self::locale::LocaleData;
#[cfg(feature = "intl-number")]
pub(crate) use self::number::NumberFormatData;
#[cfg(feature = "intl-number")]
pub(super) use self::number::{NUMBER_BOUND, NUMBER_FORMAT, NUMBER_STATICS};
#[cfg(feature = "intl-number")]
pub(crate) use self::plural::PluralRulesData;
#[cfg(feature = "intl-number")]
pub(super) use self::plural::{PLURAL_RULES, PLURAL_STATICS};
#[cfg(feature = "intl-number")]
pub(crate) use self::relative_time::RelativeTimeFormatData;
#[cfg(feature = "intl-number")]
pub(super) use self::relative_time::{RELATIVE_TIME_FORMAT, RELATIVE_TIME_STATICS};
#[cfg(feature = "intl-segmenter")]
pub(super) use self::segment::{SEGMENT_ITERATOR, SEGMENTER, SEGMENTER_STATICS, SEGMENTS};
#[cfg(feature = "intl-segmenter")]
pub(crate) use self::segment::{SegmentIteratorData, SegmenterData, SegmentsData};

pub(super) static NAMESPACE: [Native; 2] = [
    Native::method("getCanonicalLocales", 1, canonical_locales),
    Native::method("supportedValuesOf", 1, values::supported_values),
];

pub(super) fn create(ctx: &mut ExecCtx<'_, '_>) -> JsResult<()> {
    let namespace = family::new_namespace(ctx, family::INTL)?;
    set_tag(ctx, namespace, "Intl")?;
    family::install_natives(ctx, namespace, &NAMESPACE)?;
    install_class(
        ctx,
        namespace,
        family::LOCALE_CTOR,
        family::LOCALE_PROTO,
        "Intl.Locale",
        &LOCALE,
        &[],
    )?;
    install_class(
        ctx,
        namespace,
        family::LIST_FORMAT_CTOR,
        family::LIST_FORMAT_PROTO,
        "Intl.ListFormat",
        &LIST_FORMAT,
        &LIST_STATICS,
    )?;
    #[cfg(feature = "intl-datetime")]
    install_class(
        ctx,
        namespace,
        family::DATE_TIME_FORMAT_CTOR,
        family::DATE_TIME_FORMAT_PROTO,
        "Intl.DateTimeFormat",
        &DATE_TIME_FORMAT,
        &DATE_TIME_STATICS,
    )?;
    #[cfg(feature = "intl-segmenter")]
    segment::create(ctx, namespace)?;
    #[cfg(feature = "intl-displaynames")]
    display_names::create(ctx, namespace)?;
    #[cfg(feature = "intl-collator")]
    install_class(
        ctx,
        namespace,
        family::COLLATOR_CTOR,
        family::COLLATOR_PROTO,
        "Intl.Collator",
        &COLLATOR,
        &COLLATOR_STATICS,
    )?;
    #[cfg(feature = "intl-number")]
    install_class(
        ctx,
        namespace,
        family::NUMBER_FORMAT_CTOR,
        family::NUMBER_FORMAT_PROTO,
        "Intl.NumberFormat",
        &NUMBER_FORMAT,
        &NUMBER_STATICS,
    )?;
    #[cfg(feature = "intl-number")]
    install_class(
        ctx,
        namespace,
        family::PLURAL_RULES_CTOR,
        family::PLURAL_RULES_PROTO,
        "Intl.PluralRules",
        &PLURAL_RULES,
        &PLURAL_STATICS,
    )?;
    #[cfg(feature = "intl-number")]
    install_class(
        ctx,
        namespace,
        family::RELATIVE_TIME_CTOR,
        family::RELATIVE_TIME_PROTO,
        "Intl.RelativeTimeFormat",
        &RELATIVE_TIME_FORMAT,
        &RELATIVE_TIME_STATICS,
    )?;
    #[cfg(feature = "intl-number")]
    install_class(
        ctx,
        namespace,
        family::DURATION_FORMAT_CTOR,
        family::DURATION_FORMAT_PROTO,
        "Intl.DurationFormat",
        &DURATION_FORMAT,
        &DURATION_STATICS,
    )?;
    Ok(())
}

#[cfg(any(feature = "intl-number", feature = "intl-datetime"))]
pub(super) fn legacy_symbol(ctx: &mut ExecCtx<'_, '_>) -> JsResult<PropKey> {
    let id = if let Some(id) = ctx.realm().intl_legacy {
        id
    } else {
        let name = ctx.new_string("IntlLegacyConstructedSymbol")?;
        let symbol = ctx.new_symbol(Some(name), false)?;
        let ValueKind::Symbol(id) = ctx.get(symbol).decode() else {
            unreachable!()
        };
        let realm = ctx.realm_id();
        ctx.runtime.heap.realms.write(realm).unwrap().intl_legacy = Some(id);
        id
    };
    Ok(ctx.heap().symbols.get(id).unwrap().key())
}

#[cfg(any(feature = "intl-number", feature = "intl-datetime"))]
fn define_legacy_fallback<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    receiver: Handle<'s>,
    fallback: Handle<'s>,
    error: &str,
) -> JsResult<Value> {
    let key = legacy_symbol(ctx)?;
    let descriptor = property::PropertyDescriptor {
        value: Some(fallback),
        writable: Some(false),
        enumerable: Some(false),
        configurable: Some(false),
        ..Default::default()
    };
    if !property::define_own_property(ctx, receiver, key, descriptor)? {
        return Err(ctx.throw_type_error(error));
    }
    Ok(ctx.get(receiver))
}

fn set_tag<'s>(ctx: &mut ExecCtx<'_, 's>, object: Handle<'s>, name: &str) -> JsResult<()> {
    let heap = ctx.heap();
    let tag = heap.symbol_registry.well_known(WellKnown::ToStringTag);
    let key = heap.symbols.get(tag).unwrap().key();
    let value = ctx.new_string(name)?;
    super::define_data(ctx, object, key, value, PropFlags::CONFIGURABLE)
}

fn install_class<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    namespace: Handle<'s>,
    ctor: Intrinsic,
    proto: Intrinsic,
    tag: &str,
    methods: &'static [Native],
    statics: &'static [Native],
) -> JsResult<()> {
    let first = &methods[0];
    let prototype = family::new_prototype(ctx, proto, Some(ctx.realm().object_proto))?;
    let constructor = family::new_constructor(
        ctx,
        ctor,
        family::native_id(methods, 0),
        first.name,
        u32::from(first.length),
        Some(prototype),
    )?;
    family::install_natives(ctx, prototype, methods)?;
    if !statics.is_empty() {
        family::install_natives(ctx, constructor, statics)?;
    }
    set_tag(ctx, prototype, tag)?;
    let key = ctx.intern_str(first.name)?;
    super::define_data(
        ctx,
        namespace,
        key,
        constructor,
        PropFlags::WRITABLE | PropFlags::CONFIGURABLE,
    )
}

fn args_arg<'s>(ctx: &mut ExecCtx<'_, 's>, args: Args<'s>, i: usize) -> JsResult<Handle<'s>> {
    args.get(i).map_or_else(|| ctx.root(Value::UNDEFINED), Ok)
}

fn supported_locales<'s, T>(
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

fn new_object<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    target: Option<ObjId>,
    proto: Intrinsic,
) -> JsResult<Handle<'s>> {
    if let Some(target) = target {
        ctx.ordinary_create_from_intrinsic(target, proto, ObjectFlags::EXTENSIBLE, |_| {
            Ok(ObjectKind::Ordinary)
        })
    } else {
        let prototype = ctx.intrinsic(proto)?;
        ctx.make_object(Some(prototype), ObjectFlags::EXTENSIBLE, |_| {
            Ok(ObjectKind::Ordinary)
        })
    }
}

fn initialize<'s, T: Copy>(
    ctx: &mut ExecCtx<'_, 's>,
    object: Handle<'s>,
    data: T,
    wrap: impl Fn(TrackedBox<T>) -> ObjectKind,
) -> JsResult<Value> {
    let id = ctx.object_id(object)?;
    ctx.allocate(|runtime| {
        let payload = wrap(TrackedBox::new(&runtime.heap.ledger, data)?);
        runtime
            .heap
            .objects
            .write(id)
            .unwrap()
            .set_kind(&runtime.heap.ledger, payload)
    })?;
    Ok(ctx.get(object))
}

fn get<'s>(ctx: &mut ExecCtx<'_, 's>, object: Handle<'s>, key: &str) -> JsResult<Handle<'s>> {
    let key = ctx.intern_str(key)?;
    let value = property::get_property(ctx, object, key)?;
    ctx.root(value)
}

fn define<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    object: Handle<'s>,
    key: &str,
    value: Handle<'s>,
) -> JsResult<()> {
    let key = ctx.intern_str(key)?;
    super::define_data(ctx, object, key, value, PropFlags::DEFAULT_DATA)
}

pub(super) fn locale_string_args<'s>(ctx: &ExecCtx<'_, 's>, args: Args<'s>) -> [Value; 2] {
    // Arguments may come from a scope with a different brand than the element call.
    std::array::from_fn(|i| {
        args.get(i)
            .map(|arg| ctx.get(arg))
            .unwrap_or(Value::UNDEFINED)
    })
}

pub(super) fn element_locale_string<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    value: Handle<'s>,
    args: [Value; 2],
) -> JsResult<Handle<'s>> {
    let object = convert::to_object(ctx, value)?;
    let key = ctx.intern_str("toLocaleString")?;
    let method = property::get_property_with_receiver(ctx, object, key, value)?;
    let method = ctx.root(method)?;
    let locales = ctx.root(args[0])?;
    let options = ctx.root(args[1])?;
    let args = ctx.args(&[locales, options])?;
    let result = crate::ops::call::call(ctx, method, value, args)?;
    ctx.root(result)
}

fn options<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    value: Option<Handle<'s>>,
    coerce: bool,
) -> JsResult<Option<Handle<'s>>> {
    let Some(value) = value.filter(|&value| ctx.get(value) != Value::UNDEFINED) else {
        return Ok(None);
    };
    if coerce {
        return convert::to_object(ctx, value).map(Some);
    }
    ctx.object_id(value)?;
    Ok(Some(value))
}

fn option<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    options: Option<Handle<'s>>,
    key: &str,
) -> JsResult<Option<Handle<'s>>> {
    let Some(options) = options else {
        return Ok(None);
    };
    let value = get(ctx, options, key)?;
    Ok((ctx.get(value) != Value::UNDEFINED).then_some(value))
}

fn enum_option<'s, T: Copy>(
    ctx: &mut ExecCtx<'_, 's>,
    options: Option<Handle<'s>>,
    key: &str,
    valid: &[(&str, T)],
    default: T,
) -> JsResult<T> {
    let Some(value) = option(ctx, options, key)? else {
        return Ok(default);
    };
    let value = convert::to_string(ctx, value)?;
    let ValueKind::String(id) = ctx.get(value).decode() else {
        unreachable!()
    };
    valid
        .iter()
        .find(|(name, _)| {
            ctx.heap().string(id).len() as usize == name.len()
                && ctx.heap().string_units(id).eq(name.bytes().map(u16::from))
        })
        .map(|&(_, v)| v)
        .ok_or_else(|| ctx.throw_range_error("Invalid Intl option"))
}

fn option_text<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    options: Option<Handle<'s>>,
    key: &str,
) -> JsResult<Option<Charged<String>>> {
    let Some(value) = option(ctx, options, key)? else {
        return Ok(None);
    };
    let value = convert::to_string(ctx, value)?;
    let ValueKind::String(id) = ctx.get(value).decode() else {
        unreachable!()
    };
    ascii(ctx, id).map(Some)
}

fn matcher<'s>(ctx: &mut ExecCtx<'_, 's>, options: Option<Handle<'s>>) -> JsResult<()> {
    enum_option(
        ctx,
        options,
        "localeMatcher",
        &[("lookup", ()), ("best fit", ())],
        (),
    )
}

struct Charge {
    ledger: HeapLedger,
    bytes: usize,
}

impl Charge {
    fn reserve(ledger: &HeapLedger, bytes: usize) -> AllocResult<Self> {
        ledger.charge_bytes(bytes)?;
        Ok(Self {
            ledger: ledger.clone(),
            bytes,
        })
    }

    fn new(ctx: &mut ExecCtx<'_, '_>, bytes: usize) -> JsResult<Self> {
        ctx.allocate(|runtime| Self::reserve(&runtime.heap.ledger, bytes))
    }

    fn shrink(&mut self, bytes: usize) {
        self.ledger.release_bytes(self.bytes - bytes);
        self.bytes = bytes;
    }
}

impl Drop for Charge {
    fn drop(&mut self) {
        self.ledger.release_bytes(self.bytes);
    }
}

struct Charged<T>(T, Charge);

impl<T> Deref for Charged<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.0
    }
}

fn ascii(ctx: &mut ExecCtx<'_, '_>, id: StrId) -> JsResult<Charged<String>> {
    let len = ctx.heap().string(id).len();
    ctx.tick_interrupt(len)?;
    if !ctx.heap().string_units(id).all(|u| u <= 0x7f) {
        return Err(ctx.throw_range_error("Intl locale identifiers and options must use ASCII"));
    }
    let charge = Charge::new(ctx, len as usize)?;
    let mut text = String::new();
    text.try_reserve_exact(len as usize)
        .map_err(|_| ctx.throw_oom())?;
    text.extend(
        ctx.heap()
            .string_units(id)
            .map(|unit| char::from(unit as u8)),
    );
    Ok(Charged(text, charge))
}

fn scratch_bytes(len: usize) -> usize {
    // Lowercased input, split slices, and the locale's maps and sets. An entry
    // needs at least two input bytes. The constant covers sparse tree nodes.
    len.saturating_mul(128).saturating_add(4096)
}

fn scratch(ctx: &mut ExecCtx<'_, '_>, len: usize) -> JsResult<Charge> {
    Charge::new(ctx, scratch_bytes(len))
}

/// A default locale could not be set for the engine.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum LocaleError {
    /// The identifier is not a well-formed locale tag.
    InvalidIdentifier,
    /// There is not enough room in the engine's heap for the locale.
    OutOfMemory,
    /// The engine panicked, which is a bug in Sandbolt. Every later call
    /// returns [`EngineError::Internal`](crate::EngineError::Internal) with
    /// the panic's message.
    Internal,
}

impl std::fmt::Display for LocaleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::InvalidIdentifier => "invalid locale identifier",
            Self::OutOfMemory => "not enough engine heap for the locale",
            Self::Internal => "internal error in Sandbolt",
        })
    }
}

impl std::error::Error for LocaleError {}

pub(crate) struct HostLocale(Charged<Locale>);

pub(crate) fn set_locale(runtime: &mut Runtime, text: &str) -> Result<(), LocaleError> {
    let charge = runtime
        .allocate(|r| Charge::reserve(&r.heap.ledger, scratch_bytes(text.len())))
        .map_err(|_| LocaleError::OutOfMemory)?;
    let locale = Locale::parse(text).map_err(|_| LocaleError::InvalidIdentifier)?;
    runtime.locale = Some(HostLocale(Charged(locale, charge)));
    runtime.clear_local_zone_names();
    Ok(())
}

fn parse<'s>(ctx: &mut ExecCtx<'_, 's>, id: StrId) -> JsResult<Charged<Locale>> {
    let text = ascii(ctx, id)?;
    let charge = scratch(ctx, text.len())?;
    let locale =
        Locale::parse(&text).map_err(|_| ctx.throw_range_error("Invalid locale identifier"))?;
    Ok(Charged(locale, charge))
}

fn string_array<'s, 'a>(
    ctx: &mut ExecCtx<'_, 's>,
    values: impl Iterator<Item = &'a str>,
) -> JsResult<Handle<'s>> {
    let array = ctx.new_array()?;
    let value = ctx.get(array);
    for (i, text) in values.enumerate() {
        ctx.tick_interrupt(1)?;
        ctx.with_scope(|ctx| {
            let array = ctx.root(value)?;
            let item = ctx.new_string(text)?;
            array_push(ctx, array, i as u32, item)
        })?;
    }
    Ok(array)
}

fn tag<'s>(ctx: &mut ExecCtx<'_, 's>, value: Handle<'s>) -> JsResult<StrId> {
    match ctx.get(value).decode() {
        ValueKind::String(id) => return Ok(id),
        ValueKind::Object(id) => {
            if let ObjectData::Locale(locale) = &ctx.heap().object(id).data {
                return Ok(locale.0);
            }
        }
        _ => return Err(ctx.throw_type_error("Expected a locale string or object")),
    }
    let string = convert::to_string(ctx, value)?;
    let ValueKind::String(id) = ctx.get(string).decode() else {
        unreachable!()
    };
    Ok(id)
}

fn index_key(ctx: &mut ExecCtx<'_, '_>, index: u64) -> JsResult<PropKey> {
    if let Some(key) = u32::try_from(index).ok().and_then(PropKey::index) {
        return Ok(key);
    }
    ctx.intern_str(&index.to_string())
}

fn locale_list<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    arg: Option<Handle<'s>>,
) -> JsResult<TrackedVec<Charged<String>>> {
    let mut names = TrackedVec::<Charged<String>>::new();
    let Some(arg) = arg.filter(|&arg| ctx.get(arg) != Value::UNDEFINED) else {
        return Ok(names);
    };
    let mut append = |ctx: &mut ExecCtx<'_, '_>, id| {
        let Charged(locale, mut charge) = parse(ctx, id)?;
        let canonical = locale.to_string();
        drop(locale);
        for name in names.iter() {
            ctx.tick_interrupt(1)?;
            if name.0 == canonical {
                return Ok(());
            }
        }
        charge.shrink(canonical.capacity());
        ctx.allocate(|runtime| names.try_reserve(&runtime.heap.ledger, 1))?;
        names.push_reserved(Charged(canonical, charge));
        Ok(())
    };
    let value = ctx.get(arg);
    if matches!(value.decode(), ValueKind::String(_))
        || value
            .as_object()
            .is_some_and(|id| matches!(ctx.heap().object(id).data, ObjectData::Locale(_)))
    {
        let id = tag(ctx, arg)?;
        append(ctx, id)?;
        return Ok(names);
    }
    let object = convert::to_object(ctx, arg)?;
    let length = get(ctx, object, "length")?;
    let length = convert::to_length(ctx, length)?;
    let object = ctx.get(object);
    for i in 0..length {
        ctx.tick_interrupt(1)?;
        ctx.with_scope(|ctx| {
            let object = ctx.root(object)?;
            let key = index_key(ctx, i)?;
            if property::has_property(ctx, object, key)? {
                let item = property::get_property(ctx, object, key)?;
                let item = ctx.root(item)?;
                let id = tag(ctx, item)?;
                append(ctx, id)?;
            }
            Ok(())
        })?;
    }
    Ok(names)
}

fn canonical_locales<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    _: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    let names = locale_list(ctx, args.get(0))?;
    let array = string_array(ctx, names.iter().map(|s| s.as_str()))?;
    Ok(ctx.get(array))
}

#[cfg(feature = "intl-segmenter")]
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum CaseLocale {
    #[default]
    Default,
    Turkic,
    Lithuanian,
    EasternArmenian,
    Greek,
}

#[cfg(feature = "intl-segmenter")]
pub(super) fn case_locale<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    arg: Option<Handle<'s>>,
) -> JsResult<CaseLocale> {
    fn from_language(language: &str) -> CaseLocale {
        match language {
            "tr" | "az" => CaseLocale::Turkic,
            "lt" => CaseLocale::Lithuanian,
            "hy" => CaseLocale::EasternArmenian,
            "el" => CaseLocale::Greek,
            _ => CaseLocale::Default,
        }
    }

    let names = locale_list(ctx, arg)?;
    if let Some(name) = names.first() {
        return Ok(from_language(name.split('-').next().unwrap()));
    }
    Ok(if let Some(host) = &ctx.runtime.locale {
        from_language(host.0.language())
    } else {
        platform_locale().map_or(CaseLocale::Default, |locale| {
            from_language(locale.language())
        })
    })
}

fn platform_locale() -> Option<Locale> {
    platform_locale_name()
        .as_deref()
        .and_then(sandbolt_intl::posix_locale)
}

fn platform_locale_name() -> Option<String> {
    #[cfg(not(windows))]
    for key in ["LC_ALL", "LANG"] {
        if let Ok(name) = std::env::var(key)
            && !name.is_empty()
        {
            return Some(name);
        }
    }
    None
}

fn match_name<T>(
    ctx: &mut ExecCtx<'_, '_>,
    name: &str,
    lookup: impl FnOnce(&Locale) -> Option<T>,
) -> JsResult<Option<T>> {
    ctx.tick_interrupt(name.len().min(u32::MAX as usize) as u32)?;
    let _charge = scratch(ctx, name.len())?;
    let locale = Locale::parse(name).expect("canonical locale name");
    Ok(lookup(&locale))
}

fn resolve_locale<T>(
    ctx: &mut ExecCtx<'_, '_>,
    names: &[Charged<String>],
    lookup: impl Fn(&Locale) -> Option<T>,
    fallback: impl FnOnce() -> T,
) -> JsResult<T> {
    for name in names {
        if let Some(locale) = match_name(ctx, name, &lookup)? {
            return Ok(locale);
        }
    }
    let resolved = if let Some(host) = &ctx.runtime.locale {
        lookup(&host.0)
    } else {
        platform_locale().as_ref().and_then(lookup)
    };
    Ok(resolved.unwrap_or_else(fallback))
}
