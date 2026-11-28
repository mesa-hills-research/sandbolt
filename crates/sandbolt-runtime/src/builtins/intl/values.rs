use sandbolt_intl::calendar::SUPPORTED_CALENDARS;
use sandbolt_intl::collation::SUPPORTED_COLLATIONS;
use sandbolt_intl::display_names::currency_codes;
use sandbolt_intl::number::{SUPPORTED_NUMBERING_SYSTEMS, SUPPORTED_UNITS};

use crate::builtins::time_zone::primary_identifiers;

use super::*;

pub(super) fn supported_values<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    _: Handle<'s>,
    args: Args<'s>,
) -> JsResult<Value> {
    let key = args_arg(ctx, args, 0)?;
    let key = convert::to_string(ctx, key)?;
    let ValueKind::String(key) = ctx.get(key).decode() else {
        unreachable!()
    };
    let is_key = |text: &str| {
        let heap = ctx.heap();
        heap.string(key).len() as usize == text.len()
            && heap.string_units(key).eq(text.bytes().map(u16::from))
    };
    let array = if is_key("calendar") {
        string_array(ctx, SUPPORTED_CALENDARS.iter().copied())?
    } else if is_key("currency") {
        string_array(ctx, currency_codes())?
    } else if is_key("collation") {
        string_array(ctx, SUPPORTED_COLLATIONS.iter().copied())?
    } else if is_key("numberingSystem") {
        string_array(ctx, SUPPORTED_NUMBERING_SYSTEMS.iter().copied())?
    } else if is_key("unit") {
        string_array(ctx, SUPPORTED_UNITS.iter().copied())?
    } else if is_key("timeZone") {
        // The zone database is ordered for case-insensitive lookup.
        let mut names = TrackedVec::new();
        for name in primary_identifiers() {
            ctx.tick_interrupt(1)?;
            ctx.allocate(|rt| names.push(&rt.heap.ledger, name))?;
        }
        names.sort_unstable();
        string_array(ctx, names.iter().copied())?
    } else {
        return Err(ctx.throw_range_error("Invalid supported values key"));
    };
    Ok(ctx.get(array))
}
