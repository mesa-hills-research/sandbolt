mod date;
mod date_interval;
mod date_pattern;
mod duration;
mod list;
mod number;
mod number_parts;
mod number_range;
mod plural;
mod relative;
mod source;
mod zone;

use super::runner::{Release, Suite};

pub(super) fn register(suite: &mut Suite) {
    date_pattern::register(suite);
    duration::register(suite);
    list::register(suite);
    relative::register(suite);
    zone::register(suite);
    suite.add(Release::Cldr49, "format/format.txt", date::formats);
    date_interval::register(suite);
    number::register(suite);
    number_parts::register(suite);
    number_range::register(suite);
    suite.add(Release::Cldr49, "format/plurals.txt", plural::samples);
    suite.add(Release::Cldr49, "format/pluralRanges.txt", plural::ranges);
    suite.add(Release::Cldr49, "format/icu4j-plurals.txt", plural::phrases);
}
