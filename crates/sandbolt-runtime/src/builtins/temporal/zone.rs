use super::*;
use crate::builtins::time_zone::{Disambiguation, TimeZone, TimeZoneError, ZoneId};

pub(super) fn load(ctx: &mut ExecCtx<'_, '_>, name: &str) -> JsResult<TimeZone> {
    let result = TimeZone::get(name, &ctx.heap().ledger.clone(), || poll(ctx));
    result.map_err(|error| zone_error(ctx, error))
}

pub(super) fn poll(ctx: &mut ExecCtx<'_, '_>) -> Result<(), TimeZoneError> {
    ctx.check_interrupt()
        .map_err(|_| TimeZoneError::Interrupted)
}

pub(super) fn zone_error(ctx: &mut ExecCtx<'_, '_>, error: TimeZoneError) -> Abrupt {
    match error {
        TimeZoneError::InvalidIdentifier | TimeZoneError::Unavailable => {
            ctx.throw_range_error("Unknown or invalid time zone")
        }
        TimeZoneError::HeapLimit => ctx.throw_oom(),
        TimeZoneError::Interrupted => Abrupt::Interrupted,
    }
}

fn zone_text(ctx: &ExecCtx<'_, '_>, id: StrId, span: Range<usize>) -> Option<ZoneId> {
    let mut bytes = [0; ZoneId::LIMIT];
    let result = bytes.get_mut(..span.len())?;
    for (slot, unit) in result
        .iter_mut()
        .zip(ctx.heap().string_units(id).skip(span.start))
    {
        *slot = u8::try_from(unit).ok().filter(u8::is_ascii)?;
    }
    ZoneId::from_text(std::str::from_utf8(result).unwrap())
}

pub(super) fn annotation(
    ctx: &mut ExecCtx<'_, '_>,
    id: StrId,
    span: Range<usize>,
) -> JsResult<TimeZone> {
    let text = zone_text(ctx, id, span).ok_or_else(|| range(ctx))?;
    load(ctx, text.as_str())
}

pub(super) fn from_value<'s>(ctx: &mut ExecCtx<'_, 's>, item: Handle<'s>) -> JsResult<TimeZone> {
    if let Some(ObjectData::ZonedDateTime(data)) = object_data(ctx, item) {
        return Ok(data.zoned.zone.clone());
    }
    from_string(ctx, item)
}

pub(super) fn identifier<'s>(ctx: &mut ExecCtx<'_, 's>, item: Handle<'s>) -> JsResult<TimeZone> {
    let id = string_id(ctx.get(item))
        .ok_or_else(|| ctx.throw_type_error("Expected a time zone identifier"))?;
    let len = ctx.heap().string(id).len() as usize;
    annotation(ctx, id, 0..len)
}

fn from_string<'s>(ctx: &mut ExecCtx<'_, 's>, item: Handle<'s>) -> JsResult<TimeZone> {
    let id = string_id(ctx.get(item))
        .ok_or_else(|| ctx.throw_type_error("Expected a time zone identifier"))?;
    let length = ctx.heap().string(id).len() as usize;
    if let Some(text) = zone_text(ctx, id, 0..length) {
        let result = TimeZone::get(text.as_str(), &ctx.heap().ledger.clone(), || poll(ctx));
        match result {
            Ok(zone) => return Ok(zone),
            Err(TimeZoneError::InvalidIdentifier | TimeZoneError::Unavailable) => {}
            Err(error) => return Err(zone_error(ctx, error)),
        }
    }
    let parsed = parse::read(ctx, id, |i| parse::iso(parse::Goal::DateTime, i))?
        .ok_or_else(|| range(ctx))?;
    if let Some(span) = parsed.zone {
        return annotation(ctx, id, span);
    }
    match parsed.offset {
        Some(parse::Offset::Z) => Ok(TimeZone::UTC),
        Some(parse::Offset::Numeric {
            nanos,
            has_seconds: false,
        }) => Ok(TimeZone::Fixed((i128::from(nanos) / round::SECOND) as i32)),
        _ => Err(range(ctx)),
    }
}

pub(super) fn disambiguation<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    opts: Option<Handle<'s>>,
) -> JsResult<Disambiguation> {
    use Disambiguation::*;
    Ok(string_option(
        ctx,
        opts,
        "disambiguation",
        &[
            ("compatible", Compatible),
            ("earlier", Earlier),
            ("later", Later),
            ("reject", Reject),
        ],
    )?
    .unwrap_or(Compatible))
}

pub(super) fn resolve(
    ctx: &mut ExecCtx<'_, '_>,
    zone: &TimeZone,
    wall: i128,
    how: Disambiguation,
    start_of_day: bool,
) -> JsResult<i128> {
    let result = zone.resolve(wall, how, start_of_day, &mut || poll(ctx));
    let instant = result
        .map_err(|error| zone_error(ctx, error))?
        .ok_or_else(|| range(ctx))?;
    epoch::check(ctx, instant)
}
