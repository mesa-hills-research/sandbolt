use sandbolt_intl::greek_case::{ACCENT, DIAERESIS, IOTA_SUBSCRIPT, UPPER_MASK, VOWEL, letter};
use sandbolt_unicode::{CaseConv, case_conv, is_case_ignorable, is_cased};

use super::{Builder, ExecCtx, JsResult, Value, code_point, followed_by_cased};

const COMBINING_DIAERESIS: u32 = 0x10000;
const OTHER_DIACRITIC: u32 = 0x20000;

fn diacritic(cp: u32) -> u32 {
    match cp {
        0x0300..=0x0303 | 0x0311 | 0x0342 => ACCENT,
        0x0308 => COMBINING_DIAERESIS,
        0x0344 => COMBINING_DIAERESIS | ACCENT,
        0x0345 => IOTA_SUBSCRIPT,
        0x0304 | 0x0306 | 0x0313 | 0x0314 | 0x0343 => OTHER_DIACRITIC,
        _ => 0,
    }
}

#[derive(Clone, Copy)]
enum Accent {
    Combining,
    Precomposed,
}

pub(super) fn uppercase(
    ctx: &mut ExecCtx<'_, '_>,
    input: &[u16],
    mut out: Builder,
) -> JsResult<Value> {
    let mut prev_cased = false;
    let mut prev_accent = None;
    let mut i = 0;
    while i < input.len() {
        ctx.tick_interrupt(1)?;
        let (cp, next) = code_point(input, i);
        i = next;
        let after_cased = prev_cased;
        if !is_case_ignorable(cp) {
            prev_cased = is_cased(cp);
        }
        let mut data = letter(cp);
        let previous = prev_accent.take();
        if data == 0 {
            let (uppercase, count) = case_conv(cp, CaseConv::Upper);
            for &cp in &uppercase[..count] {
                out.code_point(ctx, cp)?;
            }
            continue;
        }
        let mut base = data & UPPER_MASK;
        // Losing an accent can make the next iota or upsilon look like
        // part of a diphthong. Keep the vowels distinct with a diaeresis.
        if data & VOWEL != 0 && matches!(base, 0x0399 | 0x03a5) {
            data |= match previous {
                Some(Accent::Precomposed) => DIAERESIS,
                Some(Accent::Combining) => COMBINING_DIAERESIS,
                None => 0,
            };
        }
        let precomposed = data & ACCENT != 0;
        let mut iotas = usize::from(data & IOTA_SUBSCRIPT != 0);
        while i < input.len() {
            ctx.tick_interrupt(1)?;
            let (cp, next) = code_point(input, i);
            let mark = diacritic(cp);
            if mark == 0 {
                break;
            }
            data |= mark;
            iotas += usize::from(mark == IOTA_SUBSCRIPT);
            i = next;
        }
        if data & (VOWEL | ACCENT | DIAERESIS) == VOWEL | ACCENT {
            prev_accent = Some(if precomposed {
                Accent::Precomposed
            } else {
                Accent::Combining
            });
        }
        let mut tonos = false;
        if base == 0x0397
            && data & ACCENT != 0
            && iotas == 0
            && !after_cased
            && !followed_by_cased(ctx, input, i)?
        {
            // Keep the accent on the standalone conjunction ή.
            if precomposed {
                base = 0x0389;
            } else {
                tonos = true;
            }
        } else if data & DIAERESIS != 0 && matches!(base, 0x0399 | 0x03a5) {
            base = if base == 0x0399 { 0x03aa } else { 0x03ab };
            data &= !(DIAERESIS | COMBINING_DIAERESIS);
        }
        out.code_point(ctx, base)?;
        if data & (DIAERESIS | COMBINING_DIAERESIS) != 0 {
            out.unit(ctx, 0x0308)?;
        }
        if tonos {
            out.unit(ctx, 0x0301)?;
        }
        for _ in 0..iotas {
            ctx.tick_interrupt(1)?;
            out.unit(ctx, 0x0399)?;
        }
    }
    out.value(ctx)
}
