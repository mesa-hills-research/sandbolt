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

pub(super) fn persian_month_start(year: i32, month: u8) -> i64 {
    let y = i64::from(year);
    let count = i64::from(month) - 1;
    PERSIAN_EPOCH + 365 * (y - 1) + (8 * y + 21).div_euclid(33) + 30 * count + count.min(6)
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
