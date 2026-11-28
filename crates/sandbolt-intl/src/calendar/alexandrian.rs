// The year begins on August 29 (Julian) in 284 for Coptic and in 8 for Ethiopic.
const COPTIC: i64 = -615_558;
const ETHIOPIC: i64 = -716_367;
const AMETE_ALEM_OFFSET: i64 = 5_500;

pub(super) fn month_start(year: i32, month: u8, ethiopic: bool, amete_alem: bool) -> i64 {
    let epoch = if ethiopic { ETHIOPIC } else { COPTIC };
    let year = i64::from(year) - if amete_alem { AMETE_ALEM_OFFSET } else { 0 };
    epoch + 365 * (year - 1) + year.div_euclid(4) + 30 * (i64::from(month) - 1)
}

pub(super) fn fields(day: i64, ethiopic: bool, amete_alem: bool) -> (i32, u8, u8) {
    let epoch = if ethiopic { ETHIOPIC } else { COPTIC };
    let year = (4 * (day - epoch) + 1463).div_euclid(1461)
        + if amete_alem { AMETE_ALEM_OFFSET } else { 0 };
    let year = year as i32;
    let day_of_year = day - month_start(year, 1, ethiopic, amete_alem);
    (
        year,
        (day_of_year / 30 + 1) as u8,
        (day_of_year % 30 + 1) as u8,
    )
}
