//! Calendar fields and arithmetic on days since 1970-01-01.

mod alexandrian;
mod east_asian;
mod hebrew;
mod hijri;
mod lunar_data;
mod solar;

/// Calendar identifiers supported by Temporal.
pub const SUPPORTED_CALENDARS: &[&str] = &[
    "buddhist",
    "chinese",
    "coptic",
    "dangi",
    "ethioaa",
    "ethiopic",
    "gregory",
    "hebrew",
    "indian",
    "islamic-civil",
    "islamic-tbla",
    "islamic-umalqura",
    "iso8601",
    "japanese",
    "persian",
    "roc",
];

#[derive(Clone, Copy, Debug, Default, Eq, Ord, PartialEq, PartialOrd)]
pub enum Calendar {
    Buddhist,
    Chinese,
    Coptic,
    Dangi,
    Ethioaa,
    Ethiopic,
    Gregorian,
    Hebrew,
    Indian,
    IslamicCivil,
    IslamicTabular,
    IslamicUmmAlQura,
    #[default]
    Iso,
    Japanese,
    Persian,
    Roc,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct MonthCode {
    pub number: u8,
    pub leap: bool,
}

impl MonthCode {
    pub const fn regular(number: u8) -> Self {
        Self {
            number,
            leap: false,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Fields {
    pub year: i32,
    pub era: Option<&'static str>,
    pub era_year: Option<i32>,
    pub month: u8,
    pub month_code: MonthCode,
    pub day: u8,
    pub day_of_year: u16,
    pub days_in_month: u8,
    pub days_in_year: u16,
    pub months_in_year: u8,
    pub in_leap_year: bool,
}

const JAPANESE_ERAS: &[(&str, i32, u8, u8, i32)] = &[
    ("reiwa", 2019, 5, 1, 2019),
    ("heisei", 1989, 1, 8, 1989),
    ("showa", 1926, 12, 25, 1926),
    ("taisho", 1912, 7, 30, 1912),
    ("meiji", 1873, 1, 1, 1868),
];

impl Calendar {
    pub fn parse(id: &str) -> Option<Self> {
        if id.eq_ignore_ascii_case("islamicc") {
            return Some(Self::IslamicCivil);
        }
        if id.eq_ignore_ascii_case("ethiopic-amete-alem") {
            return Some(Self::Ethioaa);
        }
        [
            Self::Buddhist,
            Self::Chinese,
            Self::Coptic,
            Self::Dangi,
            Self::Ethioaa,
            Self::Ethiopic,
            Self::Gregorian,
            Self::Hebrew,
            Self::Indian,
            Self::IslamicCivil,
            Self::IslamicTabular,
            Self::IslamicUmmAlQura,
            Self::Iso,
            Self::Japanese,
            Self::Persian,
            Self::Roc,
        ]
        .into_iter()
        .find(|cal| cal.id().eq_ignore_ascii_case(id))
    }

    pub const fn id(self) -> &'static str {
        match self {
            Self::Buddhist => "buddhist",
            Self::Chinese => "chinese",
            Self::Coptic => "coptic",
            Self::Dangi => "dangi",
            Self::Ethioaa => "ethioaa",
            Self::Ethiopic => "ethiopic",
            Self::Gregorian => "gregory",
            Self::Hebrew => "hebrew",
            Self::Indian => "indian",
            Self::IslamicCivil => "islamic-civil",
            Self::IslamicTabular => "islamic-tbla",
            Self::IslamicUmmAlQura => "islamic-umalqura",
            Self::Iso => "iso8601",
            Self::Japanese => "japanese",
            Self::Persian => "persian",
            Self::Roc => "roc",
        }
    }

    pub const fn has_eras(self) -> bool {
        !matches!(self, Self::Iso | Self::Chinese | Self::Dangi)
    }

    pub fn year_from_era(self, era: &str, era_year: i64) -> Option<i64> {
        match (self, era) {
            (Self::Gregorian | Self::Japanese, "ce" | "ad")
            | (Self::Buddhist, "be")
            | (Self::Coptic | Self::Ethiopic | Self::Hebrew, "am")
            | (Self::Ethioaa, "aa")
            | (Self::Indian, "shaka")
            | (Self::IslamicCivil | Self::IslamicTabular | Self::IslamicUmmAlQura, "ah")
            | (Self::Persian, "ap")
            | (Self::Roc, "roc") => Some(era_year),
            (Self::Gregorian | Self::Japanese, "bce" | "bc")
            | (Self::IslamicCivil | Self::IslamicTabular | Self::IslamicUmmAlQura, "bh")
            | (Self::Roc, "broc") => 1_i64.checked_sub(era_year),
            (Self::Ethiopic, "aa") => era_year.checked_sub(5500),
            (Self::Japanese, _) => JAPANESE_ERAS
                .iter()
                .find(|entry| entry.0 == era)
                .and_then(|entry| era_year.checked_add(i64::from(entry.4) - 1)),
            _ => None,
        }
    }

    fn era(self, year: i32, month: u8, day: u8) -> (Option<&'static str>, Option<i32>) {
        let (era, y) = match self {
            Self::Iso | Self::Chinese | Self::Dangi => return (None, None),
            Self::Buddhist => ("be", year),
            Self::Coptic | Self::Hebrew => ("am", year),
            Self::Indian => ("shaka", year),
            Self::IslamicCivil | Self::IslamicTabular | Self::IslamicUmmAlQura if year > 0 => {
                ("ah", year)
            }
            Self::IslamicCivil | Self::IslamicTabular | Self::IslamicUmmAlQura => ("bh", 1 - year),
            Self::Persian => ("ap", year),
            Self::Ethioaa => ("aa", year),
            Self::Ethiopic if year > 0 => ("am", year),
            Self::Ethiopic => ("aa", year + 5500),
            Self::Roc if year > 0 => ("roc", year),
            Self::Roc => ("broc", 1 - year),
            Self::Gregorian | Self::Japanese => {
                if self == Self::Japanese
                    && let Some(&(era, _, _, _, first_year)) = JAPANESE_ERAS
                        .iter()
                        .find(|&&(_, y, m, d, _)| (year, month, day) >= (y, m, d))
                {
                    (era, year - first_year + 1)
                } else if year > 0 {
                    ("ce", year)
                } else {
                    ("bce", 1 - year)
                }
            }
        };
        (Some(era), Some(y))
    }

    /// Reads a calendar date from an ISO epoch day within Temporal's range.
    pub fn fields(self, day: i64) -> Fields {
        let (year, month, date) = match self {
            Self::Coptic | Self::Ethiopic | Self::Ethioaa => {
                alexandrian::fields(day, self != Self::Coptic, self == Self::Ethioaa)
            }
            Self::IslamicCivil | Self::IslamicTabular | Self::IslamicUmmAlQura => {
                let year = hijri::year_at(
                    day,
                    self == Self::IslamicTabular,
                    self == Self::IslamicUmmAlQura,
                );
                self.fields_in_year(year, day)
            }
            Self::Chinese | Self::Dangi => {
                self.fields_in_year(east_asian::year_at(day, self == Self::Dangi), day)
            }
            Self::Hebrew => self.fields_in_year(hebrew::year_at(day), day),
            Self::Indian => self.fields_in_year(solar::indian_year_at(day), day),
            Self::Persian => self.fields_in_year(solar::persian_year_at(day), day),
            _ => {
                let (iso_year, month, date) = gregorian_fields(day);
                ((iso_year + self.year_offset()) as i32, month, date)
            }
        };
        let (era, era_year) = self.era(year, month, date);
        let year_start = self.month_start(year, 1);
        let days_in_year = (self.month_start(year + 1, 1) - year_start) as u16;
        Fields {
            year,
            era,
            era_year,
            month,
            month_code: self.month_code(year, month),
            day: date,
            day_of_year: (day - year_start + 1) as u16,
            days_in_month: self.month_length(year, month),
            days_in_year,
            months_in_year: self.months_in_year(year),
            in_leap_year: match self {
                Self::Chinese | Self::Dangi | Self::Hebrew => self.months_in_year(year) == 13,
                Self::IslamicCivil | Self::IslamicTabular | Self::IslamicUmmAlQura => {
                    days_in_year == 355
                }
                _ => days_in_year == 366,
            },
        }
    }

    fn fields_in_year(self, year: i32, day: i64) -> (i32, u8, u8) {
        let mut first = 1;
        let mut last = self.months_in_year(year);
        while first < last {
            let mid = first + (last - first).div_ceil(2);
            if self.month_start(year, mid) <= day {
                first = mid;
            } else {
                last = mid - 1;
            }
        }
        (year, first, (day - self.month_start(year, first) + 1) as u8)
    }

    pub fn resolve_month(
        self,
        year: i32,
        month: Option<i64>,
        code: Option<MonthCode>,
        constrain: bool,
    ) -> Option<u8> {
        let count = i64::from(self.months_in_year(year));
        if let Some(code) = code {
            let find = |code| (1..=count as u8).find(|&m| self.month_code(year, m) == code);
            let actual = find(code).or_else(|| {
                let common = self.common_month_code(code)?;
                constrain.then(|| find(common)).flatten()
            })?;
            return month
                .is_none_or(|m| m == i64::from(actual))
                .then_some(actual);
        }
        let month = month?;
        let month = if constrain {
            month.clamp(1, count)
        } else {
            month
        };
        (1..=count).contains(&month).then_some(month as u8)
    }

    pub fn year_intersects(self, year: i32, min: i64, max: i64) -> bool {
        self.month_start(year, 1) <= max
            && year
                .checked_add(1)
                .is_some_and(|next| self.month_start(next, 1) > min)
    }

    pub fn date(self, year: i32, month: u8, day: i64, constrain: bool) -> Option<i64> {
        if year == i32::MAX || !(1..=self.months_in_year(year)).contains(&month) {
            return None;
        }
        let max = i64::from(self.month_length(year, month));
        let day = if constrain { day.clamp(1, max) } else { day };
        (1..=max)
            .contains(&day)
            .then(|| self.month_start(year, month) + day - 1)
    }

    pub fn first_of_month(self, day: i64) -> i64 {
        let fields = self.fields(day);
        day - i64::from(fields.day) + 1
    }

    pub fn month_index(self, year: i32, month: u8) -> i64 {
        self.months_before_year(year) + i64::from(month) - 1
    }

    pub fn add(
        self,
        day: i64,
        years: i128,
        months: i128,
        days: i128,
        constrain: bool,
    ) -> Option<i64> {
        if years == 0 && months == 0 {
            return i64::try_from(i128::from(day) + days).ok();
        }
        let fields = self.fields(day);
        let year = i32::try_from(i128::from(fields.year) + years).ok()?;
        let month = self.resolve_month(year, None, Some(fields.month_code), constrain)?;
        let index = i64::try_from(i128::from(self.month_index(year, month)) + months).ok()?;
        let (year, month) = self.year_month_at(index)?;
        let result = self.date(year, month, i64::from(fields.day), constrain)?;
        i64::try_from(i128::from(result) + days).ok()
    }

    fn fixed_months(self) -> i64 {
        if matches!(self, Self::Coptic | Self::Ethioaa | Self::Ethiopic) {
            13
        } else {
            12
        }
    }

    pub fn months_in_year(self, year: i32) -> u8 {
        match self {
            Self::Hebrew => 12 + u8::from(hebrew::leap(year)),
            Self::Chinese | Self::Dangi => east_asian::data(year, self == Self::Dangi).months(),
            _ => self.fixed_months() as u8,
        }
    }

    pub fn month_code(self, year: i32, month: u8) -> MonthCode {
        match self {
            Self::Chinese | Self::Dangi => east_asian::month_code(year, month, self == Self::Dangi),
            Self::Hebrew => hebrew::month_code(year, month),
            _ => MonthCode::regular(month),
        }
    }

    fn common_month_code(self, code: MonthCode) -> Option<MonthCode> {
        match (self, code.number, code.leap) {
            (Self::Hebrew, 5, true) => Some(MonthCode::regular(6)),
            (Self::Chinese | Self::Dangi, 1..=12, true) => Some(MonthCode::regular(code.number)),
            _ => None,
        }
    }

    fn months_before_year(self, year: i32) -> i64 {
        match self {
            Self::Chinese | Self::Dangi => {
                east_asian::months_before_year(year, self == Self::Dangi)
            }
            Self::Hebrew => hebrew::months_before_year(year),
            _ => i64::from(year) * self.fixed_months(),
        }
    }

    fn year_month_at(self, index: i64) -> Option<(i32, u8)> {
        let year = match self {
            Self::Hebrew => i32::try_from((19 * i128::from(index) + 252).div_euclid(235)).ok()?,
            Self::Chinese | Self::Dangi => east_asian::year_for_month(index, self == Self::Dangi)?,
            _ => i32::try_from(index.div_euclid(self.fixed_months())).ok()?,
        };
        let month = u8::try_from(index - self.months_before_year(year) + 1).ok()?;
        Some((year, month))
    }

    fn year_offset(self) -> i64 {
        match self {
            Self::Buddhist => 543,
            Self::Roc => -1911,
            _ => 0,
        }
    }

    fn month_start(self, year: i32, month: u8) -> i64 {
        match self {
            Self::Coptic | Self::Ethiopic | Self::Ethioaa => {
                alexandrian::month_start(year, month, self != Self::Coptic, self == Self::Ethioaa)
            }
            Self::IslamicCivil | Self::IslamicTabular | Self::IslamicUmmAlQura => {
                hijri::month_start(
                    year,
                    month,
                    self == Self::IslamicTabular,
                    self == Self::IslamicUmmAlQura,
                )
            }
            Self::Chinese | Self::Dangi => {
                east_asian::data(year, self == Self::Dangi).month_start(month)
            }
            Self::Hebrew => hebrew::month_start(year, month),
            Self::Indian => solar::indian_month_start(year, month),
            Self::Persian => solar::persian_month_start(year, month),
            _ => gregorian_day(i64::from(year) - self.year_offset(), i64::from(month), 1),
        }
    }

    /// Resolves a month-day using the Chinese and Dangi reference years.
    pub fn east_asian_reference(self, code: MonthCode, day: i64, constrain: bool) -> Option<i64> {
        let dangi = self == Self::Dangi;
        let day = if constrain { day.min(30) } else { day };
        if !(1..=30).contains(&day) {
            return None;
        }
        let (year, code) = if let Some(year) = east_asian::reference_year(code, day, dangi) {
            (year, code)
        } else if constrain {
            let common = self.common_month_code(code)?;
            (east_asian::reference_year(common, day, dangi)?, common)
        } else {
            return None;
        };
        let month = self.resolve_month(year, None, Some(code), false)?;
        self.date(year, month, day, false)
    }

    fn month_length(self, year: i32, month: u8) -> u8 {
        let next = if month == self.months_in_year(year) {
            self.month_start(year + 1, 1)
        } else {
            self.month_start(year, month + 1)
        };
        (next - self.month_start(year, month)) as u8
    }
}

fn gregorian_day(year: i64, month: i64, day: i64) -> i64 {
    let year = year - i64::from(month <= 2);
    let cycle = year.div_euclid(400);
    let year = year.rem_euclid(400);
    let month = (month + 9) % 12;
    cycle * 146_097 + year * 365 + year / 4 - year / 100 + (153 * month + 2) / 5 + day - 719_469
}

fn gregorian_fields(day: i64) -> (i64, u8, u8) {
    let day = day + 719_468;
    let cycle = day.div_euclid(146_097);
    let yearday = day.rem_euclid(146_097);
    let year = (yearday - yearday / 1460 + yearday / 36524 - yearday / 146096) / 365;
    let day = yearday - (year * 365 + year / 4 - year / 100);
    let month = (5 * day + 2) / 153;
    let date = day - (153 * month + 2) / 5 + 1;
    let month = (month + 2) % 12 + 1;
    (
        cycle * 400 + year + i64::from(month <= 2),
        month as u8,
        date as u8,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_calendars_preserve_the_epoch_day() {
        for &id in SUPPORTED_CALENDARS {
            let calendar = Calendar::parse(id).unwrap();
            for day in [-100_000_001, -719_528, -1, 0, 11_016, 100_000_000] {
                let f = calendar.fields(day);
                assert_eq!(
                    calendar.date(f.year, f.month, i64::from(f.day), false),
                    Some(day)
                );
            }
        }
        assert_eq!(Calendar::Buddhist.fields(0).year, 2513);
        assert_eq!(Calendar::Roc.fields(0).year, 59);
        let cutoff = gregorian_day(1989, 1, 8);
        assert_eq!(Calendar::Japanese.fields(cutoff - 1).era, Some("showa"));
        assert_eq!(Calendar::Japanese.fields(cutoff).era, Some("heisei"));
    }

    #[test]
    fn lunar_months_remain_consecutive() {
        // Chinese and Dangi years outside 1900–2102 come from mean new moons and solar terms,
        // so check every year near the tables and a sample of Temporal's whole range.
        let computed = (-500..=2500)
            .chain((-271_822..=275_760).step_by(97))
            .chain(-271_822..=-271_800)
            .chain(275_740..=275_760);
        for (cal, years) in [
            (Calendar::Chinese, computed.clone().collect::<Vec<_>>()),
            (Calendar::Dangi, computed.collect()),
            (Calendar::IslamicUmmAlQura, vec![1299, 1300, 1600, 1601]),
        ] {
            for year in years {
                let months = cal.months_in_year(year);
                assert_eq!(
                    cal.month_code(year, 1),
                    MonthCode::regular(1),
                    "{cal:?} {year}"
                );
                for month in 1..=months {
                    let length = cal.month_length(year, month);
                    assert!(
                        (29..=30).contains(&length),
                        "{cal:?} {year}-{month}: {length}"
                    );
                }
                let next = cal.date(year + 1, 1, 1, false).unwrap();
                let last = cal.fields(next - 1);
                assert_eq!((last.year, last.month), (year, months), "{cal:?} {year}");
                assert_eq!(last.day, last.days_in_month);
                assert!((29..=30).contains(&last.day));
                assert_eq!(
                    cal.month_index(year + 1, 1),
                    cal.month_index(year, months) + 1,
                    "{cal:?} {year}"
                );
                let start = cal.date(year, 1, 1, false).unwrap();
                assert_eq!(cal.add(start, 0, i128::from(months), 0, false), Some(next));
            }
        }
    }

    #[test]
    fn leap_months_keep_their_code_when_the_ordinal_changes() {
        let adar = Calendar::Hebrew.fields(gregorian_day(2024, 2, 10));
        assert_eq!((adar.year, adar.month, adar.day), (5784, 6, 1));
        assert_eq!(
            adar.month_code,
            MonthCode {
                number: 5,
                leap: true
            }
        );
        let leap_month = Calendar::Chinese.fields(gregorian_day(2023, 3, 22));
        assert_eq!(
            (leap_month.year, leap_month.month, leap_month.day),
            (2023, 3, 1)
        );
        assert_eq!(
            leap_month.month_code,
            MonthCode {
                number: 2,
                leap: true
            }
        );
    }
}
