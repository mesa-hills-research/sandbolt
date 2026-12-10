use super::lunar_data::LunarYear;
use super::{MonthCode, gregorian_day, gregorian_fields};

const CHINESE: &[u8] = include_bytes!("../../data/calendar-chinese.bin");
const DANGI: &[u8] = include_bytes!("../../data/calendar-dangi.bin");
const FIRST: i32 = 1900;
const LAST: i32 = 2102;

const DAY: i128 = 86_400_000;
const SOLAR_YEAR: i128 = 31_556_952_000;
const SOLAR_TERM: i128 = SOLAR_YEAR / 12;
const MONTH: i128 = 2_551_442_876;
const NEW_MOON: i128 = 10_962 * DAY + (18 * 60 + 14) * 60_000;
const WINTER_SOLSTICE: i128 = 10_947 * DAY + (7 * 60 + 44) * 60_000;

fn recorded(year: i32, dangi: bool) -> Option<LunarYear> {
    LunarYear::read(if dangi { DANGI } else { CHINESE }, FIRST, year)
}

fn local_day(moment: i128) -> i64 {
    moment.div_euclid(DAY) as i64
}

fn last_period(day: i64, base: i128, period: i128) -> i128 {
    base + ((i128::from(day) + 1) * DAY - 1 - base).div_euclid(period) * period
}

// Outside the recorded years, use mean new moons and solar terms. This is the
// pingqi approximation in ICU4X's east_asian_traditional/simple.rs.
fn approximate(year: i32, dangi: bool) -> LunarYear {
    let offset = if year < FIRST {
        27_940_000
    } else if dangi {
        32_400_000
    } else {
        28_800_000
    };
    let new_year = gregorian_day(i64::from(year), 1, 1);
    let mut term = last_period(new_year - 1, WINTER_SOLSTICE + offset, SOLAR_YEAR);
    let mut moon = last_period(local_day(term), NEW_MOON + offset, MONTH);
    let mut term_number = -2;
    let mut had_leap = false;
    let mut month = 0;
    let mut long = 0u16;
    let mut leap_month = 0;
    let mut start = 0;
    loop {
        let next_moon = moon + MONTH;
        let is_leap = !had_leap && local_day(next_moon) <= local_day(term);
        if term_number == 12 && !is_leap {
            break;
        }
        // A leap month before the year's first major term is M12L, the last month of the
        // year before, so the year starts at the month after it.
        if term_number > 0 || (term_number == 0 && !is_leap) {
            if month == 0 {
                start = local_day(moon);
            }
            if local_day(next_moon) - local_day(moon) == 30 {
                long |= 1 << month;
            }
            month += 1;
            if is_leap {
                leap_month = month;
            }
        }
        if is_leap {
            had_leap = true;
        } else {
            term_number += 1;
            term += SOLAR_TERM;
        }
        moon = next_moon;
    }
    LunarYear {
        start,
        long,
        leap_month,
    }
}

pub(super) fn data(year: i32, dangi: bool) -> LunarYear {
    recorded(year, dangi).unwrap_or_else(|| {
        let mut data = approximate(year, dangi);
        // Anchor the approximate years at the ends of the tables so no days are skipped.
        let (reference_year, boundary) = if year < FIRST {
            (FIRST, recorded(FIRST, dangi).unwrap().start)
        } else {
            let last = recorded(LAST, dangi).unwrap();
            (LAST + 1, last.month_start(last.months() + 1))
        };
        let comparison = if year < FIRST {
            FIRST - 1
        } else {
            reference_year
        };
        let approx = approximate(comparison, dangi);
        let approx_start = if year < FIRST {
            approx.month_start(approx.months() + 1)
        } else {
            approx.start
        };
        data.start += boundary - approx_start;
        data
    })
}

pub(super) fn year_at(day: i64, dangi: bool) -> i32 {
    let new_year = gregorian_fields(day).0 as i32;
    new_year - i32::from(day < data(new_year, dangi).start)
}

pub(super) fn month_code(year: i32, month: u8, dangi: bool) -> MonthCode {
    let leap_at = data(year, dangi).leap_month;
    MonthCode {
        number: month - u8::from(leap_at != 0 && month >= leap_at),
        leap: month == leap_at,
    }
}

pub(super) fn months_before_year(year: i32, dangi: bool) -> i64 {
    let start = i128::from(data(year, dangi).start) * DAY;
    (start - NEW_MOON + MONTH / 2).div_euclid(MONTH) as i64
}

pub(super) fn year_for_month(index: i64, dangi: bool) -> Option<i32> {
    let day = local_day(NEW_MOON + i128::from(index) * MONTH);
    // The estimated lunation may fall a few days before the calendar starts it.
    let year = i32::try_from(gregorian_fields(day).0).ok()?;
    if index < months_before_year(year, dangi) {
        year.checked_sub(1)
    } else if index >= months_before_year(year.checked_add(1)?, dangi) {
        year.checked_add(1)
    } else {
        Some(year)
    }
}

/// Returns the extended reference year from the Temporal month-day table.
pub(super) fn reference_year(code: MonthCode, day: i64, dangi: bool) -> Option<i32> {
    Some(match (code.number, code.leap, day >= 30) {
        (1, false, true) => 1970,
        (3, false, true) if dangi => 1968,
        (3, false, true) => 1966,
        (4, false, true) => 1970,
        (6 | 8, false, true) => 1971,
        (11, false, true) => 1969,
        (11, false, false) if day > 26 => 1971,
        (12, false, _) => 1971,
        (1..=11, false, _) => 1972,
        (2, true, false) => 1947,
        (3, true, false) => 1966,
        (3, true, true) => 1955,
        (4, true, false) => 1963,
        (4, true, true) => 1944,
        (5, true, false) => 1971,
        (5, true, true) => 1952,
        (6, true, false) => 1960,
        (6, true, true) => 1941,
        (7, true, false) => 1968,
        (7, true, true) => 1938,
        (8, true, false) => 1957,
        (9, true, false) => 2014,
        (10, true, false) => 1984,
        (11, true, false) => 2033,
        _ => return None,
    })
}
