#[cfg(any(feature = "intl-number", feature = "intl-datetime"))]
use sandbolt_intl::SUPPORTED_NUMBERING_SYSTEMS;
#[cfg(any(feature = "intl-calendars", feature = "intl-datetime"))]
use sandbolt_intl::calendar::SUPPORTED_CALENDARS;
#[cfg(feature = "intl-collator")]
use sandbolt_intl::collation::SUPPORTED_COLLATIONS;
#[cfg(feature = "intl-displaynames")]
use sandbolt_intl::display_names::currency_codes;
#[cfg(all(feature = "intl-number", not(feature = "intl-displaynames")))]
use sandbolt_intl::number::SUPPORTED_CURRENCIES;
#[cfg(feature = "intl-number")]
use sandbolt_intl::number::SUPPORTED_UNITS;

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
        #[cfg(any(feature = "intl-calendars", feature = "intl-datetime"))]
        let calendars = SUPPORTED_CALENDARS;
        #[cfg(not(any(feature = "intl-calendars", feature = "intl-datetime")))]
        let calendars = ["iso8601"];
        string_array(ctx, calendars.iter().copied())?
    } else if is_key("currency") {
        #[cfg(feature = "intl-displaynames")]
        let currencies = currency_codes();
        #[cfg(all(feature = "intl-number", not(feature = "intl-displaynames")))]
        let currencies = SUPPORTED_CURRENCIES.iter().copied();
        #[cfg(not(any(feature = "intl-number", feature = "intl-displaynames")))]
        let currencies = std::iter::empty();
        string_array(ctx, currencies)?
    } else if is_key("collation") {
        #[cfg(feature = "intl-collator")]
        let collations = SUPPORTED_COLLATIONS;
        #[cfg(not(feature = "intl-collator"))]
        let collations = [];
        string_array(ctx, collations.iter().copied())?
    } else if is_key("numberingSystem") {
        #[cfg(any(feature = "intl-number", feature = "intl-datetime"))]
        let systems = SUPPORTED_NUMBERING_SYSTEMS;
        #[cfg(not(any(feature = "intl-number", feature = "intl-datetime")))]
        let systems = [];
        string_array(ctx, systems.iter().copied())?
    } else if is_key("unit") {
        #[cfg(feature = "intl-number")]
        let units = SUPPORTED_UNITS;
        #[cfg(not(feature = "intl-number"))]
        let units = [];
        string_array(ctx, units.iter().copied())?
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
