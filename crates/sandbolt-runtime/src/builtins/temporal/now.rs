use std::time::{SystemTime, UNIX_EPOCH};

use crate::builtins::time_zone::{TimeZone, with_default};

use super::civil;
use super::instant::make_instant;
use super::zoned::{Zoned, make_zoned};
use super::*;

pub(in crate::builtins) static NOW: [Native; 6] = [
    Native::method("timeZoneId", 0, time_zone_id),
    Native::method("instant", 0, instant),
    Native::method("plainDateTimeISO", 0, local::<0>),
    Native::method("zonedDateTimeISO", 0, local::<1>),
    Native::method("plainDateISO", 0, local::<2>),
    Native::method("plainTimeISO", 0, local::<3>),
];

pub(super) fn install<'s>(ctx: &mut ExecCtx<'_, 's>, temporal: Handle<'s>) -> JsResult<()> {
    let now = family::new_namespace(ctx, family::TEMPORAL_NOW)?;
    family::install_natives(ctx, now, &NOW)?;
    set_tag(ctx, now, "Temporal.Now")?;
    let key = ctx.intern_str("Now")?;
    super::super::define_data(
        ctx,
        temporal,
        key,
        now,
        PropFlags::WRITABLE | PropFlags::CONFIGURABLE,
    )
}

fn time_zone_id<'s>(ctx: &mut ExecCtx<'_, 's>, _: Handle<'s>, _: Args<'s>) -> JsResult<Value> {
    let id = with_default(ctx.runtime.time_zone.as_ref(), TimeZone::id);
    let value = ctx.new_string(id.as_str())?;
    Ok(ctx.get(value))
}

fn now() -> i128 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(duration) => duration.as_nanos() as i128,
        Err(error) => -(error.duration().as_nanos() as i128),
    }
}

fn instant<'s>(ctx: &mut ExecCtx<'_, 's>, _: Handle<'s>, _: Args<'s>) -> JsResult<Value> {
    make_instant(ctx, None, now())
}

fn local<'s, const KIND: u8>(
    ctx: &mut ExecCtx<'_, 's>,
    _: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    let zone = match args
        .get(0)
        .filter(|&item| ctx.get(item) != Value::UNDEFINED)
    {
        Some(item) => zone::from_value(ctx, item)?,
        None => with_default(ctx.runtime.time_zone.as_ref(), Clone::clone),
    };
    let ns = epoch::check(ctx, now())?;
    if KIND == 1 {
        return make_zoned(ctx, None, ns, zone);
    }
    let local = Zoned { ns, zone }.local();
    match KIND {
        0 => civil::make_date_time(ctx, None, local),
        2 => civil::make_date(ctx, None, local.date),
        _ => civil::make_time(ctx, None, local.time),
    }
}
