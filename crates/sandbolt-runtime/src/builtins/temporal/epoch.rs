use crate::heap::{BigIntData, BigIntLimbs};
use crate::object::ErrorKind;
use crate::ops::convert::{self, PreferredType};

use super::iso::EPOCH_LIMIT;
use super::*;

pub(super) const MILLISECOND: i128 = 1_000_000;

pub(super) fn check(ctx: &mut ExecCtx<'_, '_>, ns: i128) -> JsResult<i128> {
    if (-EPOCH_LIMIT..=EPOCH_LIMIT).contains(&ns) {
        Ok(ns)
    } else {
        Err(range(ctx))
    }
}

pub(super) fn from_bigint<'s>(ctx: &mut ExecCtx<'_, 's>, item: Handle<'s>) -> JsResult<i128> {
    let primitive = convert::to_primitive(ctx, item, PreferredType::Number)?;
    let ns = match primitive.decode() {
        ValueKind::ShortBigInt(n) => i128::from(n),
        ValueKind::BigInt(id) => {
            let n = ctx.heap().bigints.get(id).unwrap();
            if n.limbs.len() > 3 {
                return Err(range(ctx));
            }
            let magnitude = n
                .limbs
                .iter()
                .rev()
                .fold(0, |x, &w| (x << 32) | i128::from(w));
            if n.negative { -magnitude } else { magnitude }
        }
        ValueKind::String(id) => return from_string(ctx, id),
        ValueKind::Bool(value) => i128::from(value),
        _ => return Err(ctx.throw_type_error("Expected a BigInt")),
    };
    check(ctx, ns)
}

fn from_string(ctx: &mut ExecCtx<'_, '_>, id: StrId) -> JsResult<i128> {
    // Check the whole string even after the magnitude exceeds the limit. An
    // invalid digit still makes this a SyntaxError, not a RangeError.
    let runtime = &mut *ctx.runtime;
    let mut interrupted = false;
    let mut chars = runtime
        .heap
        .string_units(id)
        .enumerate()
        .map_while(|(i, c)| {
            if i % 1024 == 0 && runtime.vm.interrupt_handler.as_mut().is_some_and(|f| f()) {
                interrupted = true;
                None
            } else {
                Some(c)
            }
        })
        .fuse()
        .skip_while(|&c| convert::space(c))
        .peekable();
    let (negative, magnitude) = parse_bigint(&mut chars).unwrap_or((false, -1));
    if interrupted {
        ctx.take_exception();
        Err(Abrupt::Interrupted)
    } else if magnitude < 0 {
        Err(ctx.throw_error(ErrorKind::Syntax, "Invalid BigInt"))
    } else {
        check(ctx, if negative { -magnitude } else { magnitude })
    }
}

fn parse_bigint(
    chars: &mut std::iter::Peekable<impl Iterator<Item = u16>>,
) -> Option<(bool, i128)> {
    let Some(first) = chars.next() else {
        return Some((false, 0));
    };
    let signed = matches!(first, 43 | 45);
    let radix = if first == 48 {
        match chars
            .peek()
            .copied()
            .and_then(|c| u8::try_from(c).ok())
            .map(|c| c.to_ascii_lowercase())
        {
            Some(b'x') => 16,
            Some(b'o') => 8,
            Some(b'b') => 2,
            _ => 10,
        }
    } else {
        10
    };
    if radix != 10 {
        chars.next();
    }
    let mut magnitude = 0;
    let mut seen = false;
    let mut trailing = false;
    for c in (radix == 10 && !signed)
        .then_some(first)
        .into_iter()
        .chain(chars)
    {
        if convert::space(c) {
            trailing = true;
        } else {
            let digit = char::from_u32(u32::from(c))?
                .to_digit(radix)
                .filter(|_| !trailing)?;
            magnitude = (magnitude * i128::from(radix) + i128::from(digit)).min(EPOCH_LIMIT + 1);
            seen = true;
        }
    }
    seen.then_some((first == 45, magnitude))
}

pub(super) fn bigint(ctx: &mut ExecCtx<'_, '_>, ns: i128) -> JsResult<Value> {
    if let Some(short) = i64::try_from(ns).ok().and_then(Value::short_bigint) {
        return Ok(short);
    }
    let mut magnitude = ns.unsigned_abs();
    let mut words = [0; 4];
    for word in &mut words {
        *word = magnitude as u32;
        magnitude >>= 32;
    }
    let len = words.iter().rposition(|&word| word != 0).unwrap() + 1;
    let id = ctx.allocate(|runtime| {
        let heap = &mut runtime.heap;
        heap.bigints.insert(
            &heap.ledger,
            BigIntData {
                negative: ns < 0,
                limbs: BigIntLimbs::inline(&words[..len]),
            },
        )
    })?;
    Ok(Value::bigint(id))
}

pub(super) fn millis(ns: i128) -> Value {
    Value::number(ns.div_euclid(MILLISECOND) as f64)
}

pub(super) fn round_as_positive(mode: Mode, ns: i128, increment: i128) -> i128 {
    // Instant increments divide a day, so moving the origin leaves every
    // rounding boundary and half-even tie in place.
    mode.round(ns + EPOCH_LIMIT, increment) - EPOCH_LIMIT
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EngineLimits, api::JsEngine};

    #[test]
    fn epoch_bigint_string_checks_for_stop_while_reading_digits() {
        let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
        let realm = engine.default_realm();
        engine.runtime_mut().with_scope(realm, |ctx| {
            let item = ctx.new_string(&"9".repeat(4096)).unwrap();
            let mut calls = 0;
            ctx.runtime.set_interrupt_handler(Some(Box::new(move || {
                calls += 1;
                calls == 3
            })));
            assert!(matches!(from_bigint(ctx, item), Err(Abrupt::Interrupted)));
        });
    }
}
