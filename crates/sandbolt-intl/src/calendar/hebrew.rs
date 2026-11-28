use super::MonthCode;

// Tishri 1, AM 1. Delays follow the calendrical rules for a new year.
const EPOCH: i64 = -2_092_590;

pub(super) fn months_before_year(year: i32) -> i64 {
    (235 * i64::from(year) - 234).div_euclid(19)
}

pub(super) fn leap(year: i32) -> bool {
    (7 * i64::from(year) + 1).rem_euclid(19) < 7
}

fn elapsed(year: i64) -> i64 {
    let months = (235 * year - 234).div_euclid(19);
    let day = 29 * months + (12_084 + 13_753 * months).div_euclid(25_920);
    day + i64::from((3 * (day + 1)).rem_euclid(7) < 3)
}

fn start(year: i64) -> i64 {
    let elapsed_now = elapsed(year);
    let delay = if elapsed(year + 1) - elapsed_now == 356 {
        2
    } else if elapsed_now - elapsed(year - 1) == 382 {
        1
    } else {
        0
    };
    EPOCH + elapsed_now + delay
}

pub(super) fn year_at(day: i64) -> i32 {
    let mut year = 1 + ((day - EPOCH) * 98_496).div_euclid(35_975_351);
    if day < start(year) {
        year -= 1;
    } else if day >= start(year + 1) {
        year += 1;
    }
    year as i32
}

pub(super) fn month_code(year: i32, month: u8) -> MonthCode {
    match (leap(year), month) {
        (true, 6) => MonthCode {
            number: 5,
            leap: true,
        },
        (true, 7..) => MonthCode::regular(month - 1),
        _ => MonthCode::regular(month),
    }
}

pub(super) fn month_start(year: i32, month: u8) -> i64 {
    let year_start = start(i64::from(year));
    let year_length = start(i64::from(year) + 1) - year_start;
    let mut offset = 0;
    for m in 1..month {
        let code = month_code(year, m);
        offset += match (code.number, code.leap) {
            (5, true) => 30,
            (2, _) if year_length % 10 == 5 => 30,
            (3, _) if year_length % 10 == 3 => 29,
            (2 | 4 | 6 | 8 | 10 | 12, _) => 29,
            _ => 30,
        };
    }
    year_start + offset
}
