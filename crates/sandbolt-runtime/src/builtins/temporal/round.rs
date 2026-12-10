pub(super) const SECOND: i128 = 1_000_000_000;
pub(super) const MINUTE: i128 = 60 * SECOND;
pub(super) const HOUR: i128 = 60 * MINUTE;
pub(super) const DAY: i128 = 24 * HOUR;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) enum Unit {
    Year,
    Month,
    Week,
    Day,
    Hour,
    Minute,
    Second,
    Millisecond,
    Microsecond,
    Nanosecond,
}

impl Unit {
    pub(super) const ALL: [Self; 10] = [
        Self::Year,
        Self::Month,
        Self::Week,
        Self::Day,
        Self::Hour,
        Self::Minute,
        Self::Second,
        Self::Millisecond,
        Self::Microsecond,
        Self::Nanosecond,
    ];
    pub(super) const TIME: [Self; 6] = [
        Self::Hour,
        Self::Minute,
        Self::Second,
        Self::Millisecond,
        Self::Microsecond,
        Self::Nanosecond,
    ];
    pub(super) const NAMES: [&str; 10] = [
        "year",
        "month",
        "week",
        "day",
        "hour",
        "minute",
        "second",
        "millisecond",
        "microsecond",
        "nanosecond",
    ];
    pub(super) const PLURALS: [&str; 10] = [
        "years",
        "months",
        "weeks",
        "days",
        "hours",
        "minutes",
        "seconds",
        "milliseconds",
        "microseconds",
        "nanoseconds",
    ];

    pub(super) const fn nanos(self) -> Option<i128> {
        match self {
            Self::Day => Some(DAY),
            Self::Hour => Some(HOUR),
            Self::Minute => Some(MINUTE),
            Self::Second => Some(SECOND),
            Self::Millisecond => Some(1_000_000),
            Self::Microsecond => Some(1_000),
            Self::Nanosecond => Some(1),
            _ => None,
        }
    }

    pub(super) const fn valid_increment(self, increment: i128, inclusive: bool) -> bool {
        let max = match self {
            Self::Hour => 24,
            Self::Minute | Self::Second => 60,
            Self::Millisecond | Self::Microsecond | Self::Nanosecond => 1000,
            _ => return increment == 1,
        };
        increment >= 1 && (increment < max || inclusive && increment == max) && max % increment == 0
    }
}

#[derive(Clone, Copy)]
pub(super) enum Mode {
    Ceil,
    Floor,
    Expand,
    Trunc,
    HalfCeil,
    HalfFloor,
    HalfExpand,
    HalfTrunc,
    HalfEven,
}

impl Mode {
    pub(super) const OPTIONS: [(&str, Self); 9] = [
        ("ceil", Self::Ceil),
        ("floor", Self::Floor),
        ("expand", Self::Expand),
        ("trunc", Self::Trunc),
        ("halfCeil", Self::HalfCeil),
        ("halfFloor", Self::HalfFloor),
        ("halfExpand", Self::HalfExpand),
        ("halfTrunc", Self::HalfTrunc),
        ("halfEven", Self::HalfEven),
    ];

    pub(super) fn negated(self) -> Self {
        match self {
            Self::Ceil => Self::Floor,
            Self::Floor => Self::Ceil,
            Self::HalfCeil => Self::HalfFloor,
            Self::HalfFloor => Self::HalfCeil,
            mode => mode,
        }
    }

    pub(super) fn negate_if(self, negate: bool) -> Self {
        if negate { self.negated() } else { self }
    }

    // None when the increment isn't positive, such as the length of a window whose ends meet.
    pub(super) fn round(self, value: i128, increment: i128) -> Option<i128> {
        if increment <= 0 {
            return None;
        }
        let low = value.div_euclid(increment);
        let remainder = value.rem_euclid(increment);
        if remainder == 0 {
            return Some(value);
        }
        let up = match self {
            Self::Ceil => true,
            Self::Floor => false,
            Self::Expand => value >= 0,
            Self::Trunc => value < 0,
            mode => match remainder.cmp(&(increment - remainder)) {
                std::cmp::Ordering::Less => false,
                std::cmp::Ordering::Greater => true,
                std::cmp::Ordering::Equal => match mode {
                    Self::HalfCeil => true,
                    Self::HalfFloor => false,
                    Self::HalfExpand => value >= 0,
                    Self::HalfTrunc => value < 0,
                    Self::HalfEven => low % 2 != 0,
                    _ => unreachable!(),
                },
            },
        };
        (low + i128::from(up)).checked_mul(increment)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounding_ties_on_both_sides_of_zero() {
        for ((_, mode), (neg, pos)) in Mode::OPTIONS.into_iter().zip([
            (-10, 20),
            (-20, 10),
            (-20, 20),
            (-10, 10),
            (-10, 20),
            (-20, 10),
            (-20, 20),
            (-10, 10),
            (-20, 20),
        ]) {
            assert_eq!(mode.round(-15, 10), Some(neg));
            assert_eq!(mode.round(15, 10), Some(pos));
            assert_eq!(mode.round(-10, 10), Some(-10));
        }
        assert_eq!(Mode::HalfEven.round(-25, 10), Some(-20));
        assert_eq!(Mode::HalfEven.round(25, 10), Some(20));
        assert!(Unit::Minute.valid_increment(15, false));
        assert!(!Unit::Minute.valid_increment(7, false));
        assert!(!Unit::Minute.valid_increment(60, false));
        assert!(Unit::Minute.valid_increment(60, true));
    }

    #[test]
    fn rounding_to_an_empty_or_negative_increment_gives_none() {
        for (_, mode) in Mode::OPTIONS {
            assert_eq!(mode.round(15, 0), None);
            assert_eq!(mode.round(0, 0), None);
            assert_eq!(mode.round(15, -10), None);
        }
        assert_eq!(Mode::Expand.round(i128::MAX - 1, 1 << 126), None);
    }
}
