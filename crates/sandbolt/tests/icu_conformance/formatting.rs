mod plural;
mod source;

use super::runner::{Release, Suite};

pub(super) fn register(suite: &mut Suite) {
    suite.add(Release::Cldr49, "format/plurals.txt", plural::samples);
    suite.add(Release::Cldr49, "format/pluralRanges.txt", plural::ranges);
    suite.add(Release::Cldr49, "format/icu4j-plurals.txt", plural::phrases);
}
