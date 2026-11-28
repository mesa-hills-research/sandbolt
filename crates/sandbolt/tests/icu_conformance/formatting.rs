mod date;
mod date_pattern;
mod duration;
mod list;
mod number;
mod number_parts;
mod number_range;
mod plural;
mod relative;
mod source;

use super::runner::{Release, Suite};

pub(super) fn register(suite: &mut Suite) {
    date_pattern::register(suite);
    duration::register(suite);
    list::register(suite);
    relative::register(suite);
    suite.add(Release::Cldr49, "format/format.txt", date::formats);
    suite.add(
        Release::Cldr49,
        "format/dtifmtts.cpp/milliseconds",
        date::cpp_intervals,
    );
    suite.add(
        Release::Cldr49,
        "format/JavaTimeFormatTest.java",
        date::java_intervals,
    );
    number::register(suite);
    number_parts::register(suite);
    number_range::register(suite);
    suite.add(Release::Cldr49, "format/plurals.txt", plural::samples);
    suite.add(Release::Cldr49, "format/pluralRanges.txt", plural::ranges);
    suite.add(Release::Cldr49, "format/icu4j-plurals.txt", plural::phrases);
}
