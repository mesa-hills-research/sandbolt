use super::{gregorian_day, gregorian_fields};

pub(super) fn indian_month_start(year: i32, month: u8) -> i64 {
    let iso_year = i64::from(year) + 78;
    let leap = iso_year % 4 == 0 && (iso_year % 100 != 0 || iso_year % 400 == 0);
    let count = i64::from(month) - 1;
    gregorian_day(iso_year, 3, 22 - i64::from(leap))
        + 30 * count
        + (count - 1).clamp(0, 5)
        + i64::from(leap && count > 0)
}

pub(super) fn indian_year_at(day: i64) -> i32 {
    let year = (gregorian_fields(day).0 - 78) as i32;
    year - i32::from(day < indian_month_start(year, 1))
}

// The 33-year rule gives the leap years published by the Iranian calendar
// authority for 1206–1498 AP. Year 1 starts on 21 March 622 (Gregorian).
const PERSIAN_EPOCH: i64 = -492_268;

// The rule makes each of these years leap, but the next new year comes a day sooner, so the
// year after is leap instead. The list is nonLeapYears in ICU4C 79.1's
// icu4c/source/i18n/persncal.cpp.
const PERSIAN_NON_LEAP: [i64; 78] = [
    1502, 1601, 1634, 1667, 1700, 1733, 1766, 1799, 1832, 1865, 1898, 1931, 1964, 1997, 2030, 2059,
    2063, 2096, 2129, 2158, 2162, 2191, 2195, 2224, 2228, 2257, 2261, 2290, 2294, 2323, 2327, 2356,
    2360, 2389, 2393, 2422, 2426, 2455, 2459, 2488, 2492, 2521, 2525, 2554, 2558, 2587, 2591, 2620,
    2624, 2653, 2657, 2686, 2690, 2719, 2723, 2748, 2752, 2756, 2781, 2785, 2789, 2818, 2822, 2847,
    2851, 2855, 2880, 2884, 2888, 2913, 2917, 2921, 2946, 2950, 2954, 2979, 2983, 2987,
];

pub(super) fn persian_month_start(year: i32, month: u8) -> i64 {
    let y = i64::from(year);
    let count = i64::from(month) - 1;
    let early = PERSIAN_NON_LEAP.binary_search(&(y - 1)).is_ok();
    PERSIAN_EPOCH + 365 * (y - 1) + (8 * y + 21).div_euclid(33) - i64::from(early)
        + 30 * count
        + count.min(6)
}

pub(super) fn persian_year_at(day: i64) -> i32 {
    let approx = (1 + (33 * (day - PERSIAN_EPOCH) + 3).div_euclid(12_053)) as i32;
    if day < persian_month_start(approx, 1) {
        approx - 1
    } else if day >= persian_month_start(approx + 1, 1) {
        approx + 1
    } else {
        approx
    }
}
