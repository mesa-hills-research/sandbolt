use sandbolt_intl::segment::{
    Boundary, Granularity, SentenceTailoring, lookup_locale, next_boundary,
};

use crate::gc::{Trace, Tracer};
use crate::string::JsString;

use super::*;

#[derive(Clone, Copy, Debug)]
pub struct SegmenterData {
    locale: &'static str,
    granularity: Granularity,
}

impl Trace for SegmenterData {
    fn trace(&self, _: &Tracer<'_>) {}
}

#[derive(Clone, Copy, Debug)]
pub struct SegmentsData {
    input: StrId,
    granularity: Granularity,
    sentence_tailoring: SentenceTailoring,
}

impl Trace for SegmentsData {
    fn trace(&self, tracer: &Tracer<'_>) {
        self.input.trace(tracer);
    }
}

#[derive(Clone, Copy, Debug)]
pub struct SegmentIteratorData {
    segments: SegmentsData,
    index: u32,
}

impl Trace for SegmentIteratorData {
    fn trace(&self, tracer: &Tracer<'_>) {
        self.segments.trace(tracer);
    }
}

pub(in crate::builtins) static SEGMENTER: [Native; 3] = [
    Native::constructor("Segmenter", 0, construct),
    Native::method("segment", 1, segment),
    Native::method("resolvedOptions", 0, resolved_options),
];

pub(in crate::builtins) static SEGMENTER_STATICS: [Native; 1] = [Native::method(
    "supportedLocalesOf",
    1,
    supported_locales_of,
)];

pub(in crate::builtins) static SEGMENTS: [Native; 2] = [
    Native::method("containing", 1, containing),
    Native::method("[Symbol.iterator]", 0, iterator),
];

pub(in crate::builtins) static SEGMENT_ITERATOR: [Native; 1] = [Native::method("next", 0, next)];

pub(super) fn create<'s>(ctx: &mut ExecCtx<'_, 's>, namespace: Handle<'s>) -> JsResult<()> {
    install_class(
        ctx,
        namespace,
        family::SEGMENTER_CTOR,
        family::SEGMENTER_PROTO,
        "Intl.Segmenter",
        &SEGMENTER,
        &SEGMENTER_STATICS,
    )?;
    let segments =
        family::new_prototype(ctx, family::SEGMENTS_PROTO, Some(ctx.realm().object_proto))?;
    let containing_key = ctx.intern_str("containing")?;
    let iterator_key = ctx.heap().symbol_registry.well_known(WellKnown::Iterator);
    let iterator_key = ctx.heap().symbols.get(iterator_key).unwrap().key();
    for (i, key) in [containing_key, iterator_key].into_iter().enumerate() {
        let native = &SEGMENTS[i];
        super::super::install_method(
            ctx,
            segments,
            key,
            family::native_id(&SEGMENTS, i),
            native.name,
            u32::from(native.length),
        )?;
    }
    let iterator = family::new_prototype(
        ctx,
        family::SEGMENT_ITERATOR_PROTO,
        Some(ctx.realm().iterator_proto),
    )?;
    family::install_natives(ctx, iterator, &SEGMENT_ITERATOR)?;
    set_tag(ctx, iterator, "Segmenter String Iterator")
}

fn construct<'s>(ctx: &mut ExecCtx<'_, 's>, _: Handle<'s>, args: Args<'s>) -> JsResult<Value> {
    let target = ctx
        .new_target()
        .ok_or_else(|| ctx.throw_type_error("Intl.Segmenter requires new"))?;
    let object = new_object(ctx, Some(target), family::SEGMENTER_PROTO)?;
    let names = locale_list(ctx, args.get(0))?;
    let options = options(ctx, args.get(1), false)?;
    matcher(ctx, options)?;
    let granularity = enum_option(
        ctx,
        options,
        "granularity",
        &[
            ("grapheme", Granularity::Grapheme),
            ("word", Granularity::Word),
            ("sentence", Granularity::Sentence),
        ],
        Granularity::Grapheme,
    )?;
    let locale = resolve_locale(ctx, &names, lookup_locale, || "en-US")?;
    initialize(
        ctx,
        object,
        SegmenterData {
            locale,
            granularity,
        },
        ObjectData::Segmenter,
    )
}

fn supported_locales_of<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    _: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    supported_locales(ctx, args, lookup_locale)
}

fn receiver<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>) -> JsResult<SegmenterData> {
    if let Some(id) = ctx.get(this).as_object()
        && let ObjectData::Segmenter(data) = &ctx.heap().object(id).data
    {
        return Ok(**data);
    }
    Err(ctx.throw_type_error("Incompatible Intl.Segmenter receiver"))
}

fn resolved_options<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    this: Handle<'s>,
    _: Args<'s>,
) -> JsResult<Value> {
    let data = receiver(ctx, this)?;
    let result = ctx.new_object()?;
    for (key, text) in [
        ("locale", data.locale),
        ("granularity", data.granularity.name()),
    ] {
        let value = ctx.new_string(text)?;
        define(ctx, result, key, value)?;
    }
    Ok(ctx.get(result))
}

fn segment<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>, args: Args<'s>) -> JsResult<Value> {
    let data = receiver(ctx, this)?;
    let argument = args_arg(ctx, args, 0)?;
    let input = convert::to_string(ctx, argument)?;
    let ValueKind::String(input) = ctx.get(input).decode() else {
        unreachable!()
    };
    let segments = new_object(ctx, None, family::SEGMENTS_PROTO)?;
    initialize(
        ctx,
        segments,
        SegmentsData {
            input,
            granularity: data.granularity,
            sentence_tailoring: SentenceTailoring::for_locale(data.locale),
        },
        ObjectData::Segments,
    )
}

fn segments_receiver<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>) -> JsResult<SegmentsData> {
    if let Some(id) = ctx.get(this).as_object()
        && let ObjectData::Segments(data) = &ctx.heap().object(id).data
    {
        return Ok(**data);
    }
    Err(ctx.throw_type_error("Incompatible Segments receiver"))
}

fn following(
    ctx: &mut ExecCtx<'_, '_>,
    data: SegmentsData,
    index: u32,
) -> JsResult<Option<Boundary>> {
    next_boundary(data.granularity, data.sentence_tailoring, index, |i| {
        ctx.tick_interrupt(1)?;
        Ok(JsString::unit_at(&ctx.heap().strings, data.input, i))
    })
}

fn segment_data<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    data: SegmentsData,
    start: u32,
    boundary: Boundary,
) -> JsResult<Handle<'s>> {
    let input = ctx.root(Value::string(data.input))?;
    let segment = ctx.string_slice(input, start as usize, boundary.end as usize)?;
    let index = ctx.root(Value::number(f64::from(start)))?;
    let result = ctx.new_object()?;
    define(ctx, result, "segment", segment)?;
    define(ctx, result, "index", index)?;
    define(ctx, result, "input", input)?;
    if data.granularity == Granularity::Word {
        let word_like = ctx.root(Value::bool(boundary.word_like))?;
        define(ctx, result, "isWordLike", word_like)?;
    }
    Ok(result)
}

fn containing<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>, args: Args<'s>) -> JsResult<Value> {
    let data = segments_receiver(ctx, this)?;
    let index = args_arg(ctx, args, 0)?;
    let index = convert::to_integer_or_infinity(ctx, index)?;
    if index < 0.0 || index >= f64::from(ctx.heap().string(data.input).len()) {
        return Ok(Value::UNDEFINED);
    }
    let mut start = 0;
    loop {
        let boundary = following(ctx, data, start)?.expect("index within input");
        if index < f64::from(boundary.end) {
            return segment_data(ctx, data, start, boundary).map(|result| ctx.get(result));
        }
        start = boundary.end;
    }
}

fn iterator<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>, _: Args<'s>) -> JsResult<Value> {
    let segments = segments_receiver(ctx, this)?;
    let iterator = new_object(ctx, None, family::SEGMENT_ITERATOR_PROTO)?;
    initialize(
        ctx,
        iterator,
        SegmentIteratorData { segments, index: 0 },
        ObjectData::SegmentIterator,
    )
}

fn next<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>, _: Args<'s>) -> JsResult<Value> {
    let id = ctx.object_id(this)?;
    let ObjectData::SegmentIterator(data) = &ctx.heap().object(id).data else {
        return Err(ctx.throw_type_error("Incompatible Segmenter String Iterator receiver"));
    };
    let data = **data;
    if let Some(boundary) = following(ctx, data.segments, data.index)? {
        let ObjectData::SegmentIterator(state) =
            &mut ctx.runtime.heap.objects.write(id).unwrap().data
        else {
            unreachable!()
        };
        state.index = boundary.end;
        let value = segment_data(ctx, data.segments, data.index, boundary)?;
        iterator_result(ctx, value, false)
    } else {
        let value = ctx.root(Value::UNDEFINED)?;
        iterator_result(ctx, value, true)
    }
}

fn iterator_result<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    value: Handle<'s>,
    done: bool,
) -> JsResult<Value> {
    let result = ctx.new_object()?;
    define(ctx, result, "value", value)?;
    let done = ctx.root(Value::bool(done))?;
    define(ctx, result, "done", done)?;
    Ok(ctx.get(result))
}
