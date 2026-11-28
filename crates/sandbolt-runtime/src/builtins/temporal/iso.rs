use super::Calendar;
use super::round::{DAY, Unit};

pub(super) const EPOCH_LIMIT: i128 = 100_000_000 * DAY;
pub(super) const DATE_MIN: i64 = -100_000_001;
pub(super) const DATE_MAX: i64 = 100_000_000;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) struct Date {
    pub year: i32,
    pub month: u8,
    pub day: u8,
    pub calendar: Calendar,
}

impl Date {
    pub(super) fn new(year: i64, month: i64, day: i64, constrain: bool) -> Option<Self> {
        let year = i32::try_from(year).ok()?;
        let month = if constrain { month.clamp(1, 12) } else { month };
        if !(1..=12).contains(&month) {
            return None;
        }
        let max = i64::from(month_days(year, month as u8));
        let day = if constrain { day.clamp(1, max) } else { day };
        (1..=max).contains(&day).then_some(Self {
            year,
            month: month as u8,
            day: day as u8,
            calendar: Calendar::Iso,
        })
    }

    pub(super) fn in_range(self) -> bool {
        (DATE_MIN..=DATE_MAX).contains(&self.days())
    }

    pub(super) fn days(self) -> i64 {
        let march_year = i64::from(self.year) - i64::from(self.month <= 2);
        let era = march_year.div_euclid(400);
        let year = march_year.rem_euclid(400);
        let march_month = (i64::from(self.month) + 9) % 12;
        let day = (153 * march_month + 2) / 5 + i64::from(self.day) - 1;
        era * 146_097 + year * 365 + year / 4 - year / 100 + day - 719_468
    }

    pub(super) fn from_days(days: i64) -> Option<Self> {
        let days = days.checked_add(719_468)?;
        let era = days.div_euclid(146_097);
        let year_day = days.rem_euclid(146_097);
        let year = (year_day - year_day / 1460 + year_day / 36524 - year_day / 146096) / 365;
        let day = year_day - (year * 365 + year / 4 - year / 100);
        let march_month = (5 * day + 2) / 153;
        let month = ((march_month + 2) % 12 + 1) as u8;
        Some(Self {
            year: i32::try_from(era * 400 + year + i64::from(month <= 2)).ok()?,
            month,
            day: (day - (153 * march_month + 2) / 5 + 1) as u8,
            calendar: Calendar::Iso,
        })
    }

    pub(super) fn with_calendar(self, calendar: Calendar) -> Self {
        Self { calendar, ..self }
    }

    pub(super) fn first_of_month(self) -> Self {
        #[cfg(feature = "intl-calendars")]
        if self.calendar != Calendar::Iso {
            return Self::from_days(self.calendar.first_of_month(self.days()))
                .unwrap()
                .with_calendar(self.calendar);
        }
        Self { day: 1, ..self }
    }

    pub(super) fn weekday(self) -> i64 {
        (self.days() + 3).rem_euclid(7) + 1
    }

    pub(super) fn day_of_year(self) -> i64 {
        self.days()
            - Self {
                month: 1,
                day: 1,
                ..self
            }
            .days()
            + 1
    }

    pub(super) fn week(self) -> (i64, i32) {
        let thursday = Self::from_days(self.days() + 4 - self.weekday()).unwrap();
        ((thursday.day_of_year() - 1) / 7 + 1, thursday.year)
    }

    pub(super) fn add(
        self,
        years: i128,
        months: i128,
        weeks: i128,
        days: i128,
        constrain: bool,
    ) -> Option<Self> {
        #[cfg(feature = "intl-calendars")]
        if self.calendar != Calendar::Iso {
            let day = self
                .calendar
                .add(self.days(), years, months, weeks * 7 + days, constrain)?;
            return Some(Self::from_days(day)?.with_calendar(self.calendar));
        }
        let month_index =
            (i128::from(self.year) + years) * 12 + i128::from(self.month) - 1 + months;
        let year = i64::try_from(month_index.div_euclid(12)).ok()?;
        let month = month_index.rem_euclid(12) as i64 + 1;
        let intermediate = Self::new(year, month, i64::from(self.day), constrain)?;
        Self::from_days(i64::try_from(i128::from(intermediate.days()) + weeks * 7 + days).ok()?)
    }
}

pub(super) const fn leap(year: i32) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

pub(super) const fn month_days(year: i32, month: u8) -> u8 {
    match month {
        2 if leap(year) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, Ord, PartialEq, PartialOrd)]
pub(super) struct Time(pub i64);

impl Time {
    pub(super) fn new(values: [i64; 6], constrain: bool) -> Option<Self> {
        let mut result = 0;
        for ((value, limit), unit) in values
            .into_iter()
            .zip([23, 59, 59, 999, 999, 999])
            .zip(Unit::TIME)
        {
            let value = if constrain {
                value.clamp(0, limit)
            } else {
                value
            };
            if !(0..=limit).contains(&value) {
                return None;
            }
            result += value * unit.nanos().unwrap() as i64;
        }
        Some(Self(result))
    }

    pub(super) fn field(self, unit: Unit) -> i64 {
        let n = self.0 / unit.nanos().unwrap() as i64;
        n % match unit {
            Unit::Hour => 24,
            Unit::Minute | Unit::Second => 60,
            _ => 1000,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) struct DateTime {
    pub date: Date,
    pub time: Time,
}

impl DateTime {
    pub(super) fn nanos(self) -> i128 {
        i128::from(self.date.days()) * DAY + i128::from(self.time.0)
    }

    pub(super) fn from_nanos(nanos: i128) -> Option<Self> {
        Some(Self {
            date: Date::from_days(i64::try_from(nanos.div_euclid(DAY)).ok()?)?,
            time: Time(nanos.rem_euclid(DAY) as i64),
        })
    }

    pub(super) fn in_range(self) -> bool {
        self.nanos().abs() < EPOCH_LIMIT + DAY
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_date_and_epoch_days_are_inverses() {
        for (y, m, d, days) in [
            (-271821, 4, 19, DATE_MIN),
            (1969, 12, 31, -1),
            (1970, 1, 1, 0),
            (2000, 2, 29, 11016),
            (275760, 9, 13, DATE_MAX),
        ] {
            let date = Date::new(y, m, d, false).unwrap();
            assert_eq!(date.days(), days);
            assert_eq!(Date::from_days(days), Some(date));
        }
        for days in -146_097..146_097 {
            assert_eq!(Date::from_days(days).unwrap().days(), days);
        }
    }

    #[test]
    fn plain_date_accepts_one_more_midnight_than_plain_date_time() {
        let date = Date::from_days(DATE_MIN).unwrap();
        assert!(date.in_range());
        assert!(
            !DateTime {
                date,
                time: Time(0)
            }
            .in_range()
        );
        assert!(
            DateTime {
                date,
                time: Time(1)
            }
            .in_range()
        );
        let before_epoch = DateTime::from_nanos(-1).unwrap();
        assert_eq!(before_epoch.date, Date::new(1969, 12, 31, false).unwrap());
        assert_eq!(before_epoch.time, Time(DAY as i64 - 1));
        assert_eq!(before_epoch.nanos(), -1);
    }

    #[test]
    fn week_year_follows_thursday_and_date_add_constrains_before_days() {
        let new_year = Date::new(2021, 1, 1, false).unwrap();
        assert_eq!(new_year.week(), (53, 2020));
        assert_eq!(new_year.weekday(), 5);
        let date = Date::new(2020, 1, 31, false).unwrap();
        assert_eq!(date.add(0, 1, 0, 1, true), Date::new(2020, 3, 1, false));
        assert_eq!(date.add(0, 1, 0, 1, false), None);
    }
}
