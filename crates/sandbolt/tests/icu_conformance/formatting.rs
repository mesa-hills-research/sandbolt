mod date;
mod duration;
mod list;
mod number;
mod plural;
mod relative;
mod source;

use super::runner::{Release, Suite};

pub(super) fn register(suite: &mut Suite) {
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
    suite.add(
        Release::Cldr49,
        "format/numberpermutationtest.txt",
        number::permutations,
    );
    suite.add(Release::Cldr49, "format/dcfmtest.txt", number::decimal);
    suite.add(
        Release::Cldr49,
        "format/numberformattestspecification.txt",
        number::specification,
    );
    suite.add(
        Release::Cldr49,
        "format/NumberFormatTestCases.txt",
        number::c_cases,
    );
    suite.add(
        Release::Cldr49,
        "format/icu4j-NumberFormatTestCases.txt",
        number::java_cases,
    );
    suite.add(Release::Cldr49, "format/plurals.txt", plural::samples);
    suite.add(Release::Cldr49, "format/pluralRanges.txt", plural::ranges);
    suite.add(Release::Cldr49, "format/icu4j-plurals.txt", plural::phrases);
}
