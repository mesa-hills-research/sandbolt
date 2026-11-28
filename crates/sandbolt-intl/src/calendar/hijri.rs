use super::lunar_data::LunarYear;

// 16 July 622 (Julian). The tabular astronomical epoch is one day earlier.
const FRIDAY: i64 = -492_148;
const UMM_AL_QURA: &[u8] = include_bytes!("../../data/calendar-ummalqura.bin");

fn umm_al_qura(year: i32) -> Option<LunarYear> {
    LunarYear::read(UMM_AL_QURA, 1300, year)
}

pub(super) fn month_start(year: i32, month: u8, thursday: bool, observed: bool) -> i64 {
    if observed && let Some(year) = umm_al_qura(year) {
        return year.month_start(month);
    }
    let year = i64::from(year);
    let month = i64::from(month);
    FRIDAY - i64::from(thursday)
        + 354 * (year - 1)
        + (11 * year + 3).div_euclid(30)
        + 29 * (month - 1)
        + month / 2
}

pub(super) fn year_at(day: i64, thursday: bool, observed: bool) -> i32 {
    let days = day - FRIDAY + i64::from(thursday);
    let mut year = (30 * days + 10_646).div_euclid(10_631) as i32;
    if observed {
        if day < month_start(year, 1, thursday, true) {
            year -= 1;
        } else if day >= month_start(year + 1, 1, thursday, true) {
            year += 1;
        }
    }
    year
}
