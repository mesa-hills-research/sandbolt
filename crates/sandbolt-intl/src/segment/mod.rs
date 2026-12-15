//! Unicode text boundaries (UAX #29) over UTF-16 with CLDR sentence tailoring.

mod data;
mod dictionary;

pub use dictionary::{DictionaryPoint, WordSource, word_boundaries};

use data::{Dictionary, Grapheme, Indic, Pictographic, Sentence, Word, WordLike};

pub fn lookup_locale(locale: &crate::Locale) -> Option<&'static str> {
    let key = locale.base_name().to_ascii_lowercase();
    crate::lookup_prefix(data::LOCALES, &key).map(|(_, name)| name)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Granularity {
    Grapheme,
    Word,
    Sentence,
}

impl Granularity {
    pub fn name(self) -> &'static str {
        match self {
            Self::Grapheme => "grapheme",
            Self::Word => "word",
            Self::Sentence => "sentence",
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub enum SentenceTailoring {
    #[default]
    Default,
    Greek,
}

impl SentenceTailoring {
    pub fn for_locale(locale: &str) -> Self {
        if locale.split('-').next() == Some("el") {
            Self::Greek
        } else {
            Self::Default
        }
    }

    fn class(self, cp: u32) -> Sentence {
        if matches!(self, Self::Greek) && data::GREEK_TERMINALS.contains(&cp) {
            Sentence::STerm
        } else {
            Sentence::of(cp)
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Boundary {
    pub end: u32,
    pub word_like: bool,
}

fn class(data: &[u8], cp: u32) -> usize {
    const MASK: u32 = (1 << 21) - 1;
    let runs = data.as_chunks::<4>().0;
    let i = runs.partition_point(|&run| u32::from_le_bytes(run) & MASK <= cp);
    (u32::from_le_bytes(runs[i - 1]) >> 21) as usize
}

struct Text<F>(F);

impl<F, E> Text<F>
where
    F: FnMut(u32) -> Result<Option<u16>, E>,
{
    fn at(&mut self, i: u32) -> Result<Option<(u32, u32)>, E> {
        let Some(a) = (self.0)(i)? else {
            return Ok(None);
        };
        if (0xd800..=0xdbff).contains(&a)
            && let Some(b @ 0xdc00..=0xdfff) = (self.0)(i + 1)?
        {
            return Ok(Some((
                0x10000 + (u32::from(a - 0xd800) << 10) + u32::from(b - 0xdc00),
                i + 2,
            )));
        }
        Ok(Some((u32::from(a), i + 1)))
    }
}

/// Finds a Unicode rule boundary. Use [`word_boundaries`] for dictionary breaks.
/// `unit` reads one UTF-16 unit
/// and can interrupt the scan, including reads made by lookahead rules.
pub fn next_boundary<E>(
    granularity: Granularity,
    tailoring: SentenceTailoring,
    start: u32,
    unit: impl FnMut(u32) -> Result<Option<u16>, E>,
) -> Result<Option<Boundary>, E> {
    let mut text = Text(unit);
    let Some((first, next)) = text.at(start)? else {
        return Ok(None);
    };
    let (end, word_like) = match granularity {
        Granularity::Grapheme => (grapheme(&mut text, first, next)?, false),
        Granularity::Word => {
            let rule = word(&mut text, start, first, next, false)?;
            (rule.boundary.end, rule.boundary.word_like)
        }
        Granularity::Sentence => (sentence(&mut text, tailoring, first, next)?, false),
    };
    Ok(Some(Boundary { end, word_like }))
}

fn grapheme<E>(
    text: &mut Text<impl FnMut(u32) -> Result<Option<u16>, E>>,
    first: u32,
    mut i: u32,
) -> Result<u32, E> {
    use Grapheme::*;
    let control = |g| matches!(g, Cr | Lf | Control);
    let mut left = Grapheme::of(first);
    let mut ri_odd = left == RegionalIndicator;
    let mut pictographic = Pictographic::of(first) == Pictographic::Yes;
    let mut emoji_zwj = false;
    let mut indic = if Indic::of(first) == Indic::Consonant {
        Indic::Consonant
    } else {
        Indic::Other
    };
    while let Some((cp, next)) = text.at(i)? {
        let right = Grapheme::of(cp);
        let right_indic = Indic::of(cp);
        let right_emoji = Pictographic::of(cp) == Pictographic::Yes;
        // GB3–GB13, in order.
        let join = if (left, right) == (Cr, Lf) {
            true
        } else if control(left) || control(right) {
            false
        } else {
            matches!(
                (left, right),
                (L, L | V | Lv | Lvt) | (Lv | V, V | T) | (Lvt | T, T)
            ) || matches!(right, Extend | Zwj | SpacingMark)
                || left == Prepend
                || indic == Indic::Linker && right_indic == Indic::Consonant
                || emoji_zwj && right_emoji
                || ri_odd && right == RegionalIndicator
        };
        if !join {
            break;
        }
        ri_odd = right == RegionalIndicator && !ri_odd;
        emoji_zwj = pictographic && right == Zwj;
        pictographic = right_emoji || pictographic && right == Extend;
        indic = match right_indic {
            Indic::Consonant => Indic::Consonant,
            Indic::Linker if indic != Indic::Other => Indic::Linker,
            Indic::Extend => indic,
            _ => Indic::Other,
        };
        left = right;
        i = next;
    }
    Ok(i)
}

impl Word {
    fn ignored(self) -> bool {
        matches!(self, Self::Extend | Self::Format | Self::Zwj)
    }

    fn newline(self) -> bool {
        matches!(self, Self::Cr | Self::Lf | Self::Newline)
    }

    fn letter(self) -> bool {
        matches!(self, Self::ALetter | Self::HebrewLetter)
    }

    fn mid_letter(self) -> bool {
        matches!(self, Self::MidLetter | Self::MidNumLet | Self::SingleQuote)
    }

    fn mid_number(self) -> bool {
        matches!(self, Self::MidNum | Self::MidNumLet | Self::SingleQuote)
    }

    fn word_like(self, cp: u32) -> bool {
        self.letter()
            || matches!(self, Self::Numeric | Self::Katakana)
            || !self.ignored() && WordLike::of(cp) == WordLike::Yes
    }
}

#[derive(Clone, Copy)]
struct WordPoint {
    kind: Word,
    dictionary: Dictionary,
    kana_kanji: bool,
    hangul: bool,
}

impl WordPoint {
    fn of(cp: u32, tailored: bool) -> Self {
        let original = Word::of(cp);
        let dictionary = if tailored {
            Dictionary::of(cp)
        } else {
            Dictionary::Other
        };
        let kana_kanji = tailored
            && (original == Word::Katakana
                || dictionary == Dictionary::Han
                || dictionary == Dictionary::Cj && original != Word::Extend);
        let hangul = tailored && (0xac00..=0xd7a3).contains(&cp);
        let kind = match dictionary {
            _ if hangul => Word::Other,
            Dictionary::Han if matches!(original, Word::ALetter | Word::Extend) => Word::Other,
            Dictionary::Cj if original == Word::ALetter => Word::Other,
            script
                if script.complex()
                    && original != Word::Extend
                    && Grapheme::of(cp) != Grapheme::Control =>
            {
                Word::ALetter
            }
            _ => original,
        };
        Self {
            kind,
            dictionary,
            kana_kanji,
            hangul,
        }
    }

    fn starts_dictionary(self) -> bool {
        self.kana_kanji || self.hangul || self.dictionary.complex()
    }
}

fn word_ahead<E>(
    text: &mut Text<impl FnMut(u32) -> Result<Option<u16>, E>>,
    mut i: u32,
    tailored: bool,
) -> Result<Word, E> {
    while let Some((cp, next)) = text.at(i)? {
        let kind = WordPoint::of(cp, tailored).kind;
        if !kind.ignored() {
            return Ok(kind);
        }
        i = next;
    }
    Ok(Word::Other)
}

struct RuleWord {
    boundary: Boundary,
    dictionary_start: Option<u32>,
}

fn word<E>(
    text: &mut Text<impl FnMut(u32) -> Result<Option<u16>, E>>,
    start: u32,
    first: u32,
    mut i: u32,
    tailored: bool,
) -> Result<RuleWord, E> {
    use Word::*;
    let first_point = WordPoint::of(first, tailored);
    let mut left = first_point.kind;
    let mut previous = first_point;
    let mut dictionary_start = first_point.starts_dictionary().then_some(start);
    let mut before = Other;
    let mut ri_odd = left == RegionalIndicator;
    let mut word_like = left.word_like(first);
    while let Some((cp, next)) = text.at(i)? {
        let point = WordPoint::of(cp, tailored);
        let (raw_left, right) = (previous.kind, point.kind);
        // WB3–WB4 use adjacent code points. WB5 onward ignore Extend,
        // Format, and Zwj except at the start of a segment.
        let join = if (raw_left, right) == (Cr, Lf) {
            true
        } else if raw_left.newline() || right.newline() {
            false
        } else if raw_left == Zwj && Pictographic::of(cp) == Pictographic::Yes
            || (raw_left, right) == (WSegSpace, WSegSpace)
            || right.ignored()
            || previous.kana_kanji && point.kana_kanji
            || previous.hangul && point.hangul
        {
            true
        } else {
            let left_num = left == Numeric;
            let right_num = right == Numeric;
            let l_word = left.letter() || left_num || left == Katakana;
            let r_word = right.letter() || right_num || right == Katakana;
            if left.letter() && (right.letter() || right_num)
                || left_num && (right.letter() || right_num)
                || matches!(
                    (left, right),
                    (HebrewLetter, SingleQuote) | (Katakana, Katakana)
                )
                || (l_word || left == ExtendNumLet) && right == ExtendNumLet
                || left == ExtendNumLet && r_word
                || before.letter() && left.mid_letter() && right.letter()
                || (before, left, right) == (HebrewLetter, DoubleQuote, HebrewLetter)
                || before == Numeric && left.mid_number() && right_num
                || ri_odd && right == RegionalIndicator
            {
                true
            } else if left.letter() && right.mid_letter() {
                word_ahead(text, next, tailored)?.letter()
            } else if left == HebrewLetter && right == DoubleQuote {
                word_ahead(text, next, tailored)? == HebrewLetter
            } else if left_num && right.mid_number() {
                word_ahead(text, next, tailored)? == Numeric
            } else {
                false
            }
        };
        if !join {
            break;
        }
        if point.starts_dictionary() {
            dictionary_start.get_or_insert(i);
        }
        if first_point.hangul && right.ignored() {
            // Hangul syllables have word status only without a trailing mark.
            word_like = false;
        }
        word_like |= right.word_like(cp);
        if !right.ignored() {
            ri_odd = right == RegionalIndicator && !ri_odd;
            before = left;
            left = right;
        }
        previous = point;
        i = next;
    }
    Ok(RuleWord {
        boundary: Boundary { end: i, word_like },
        dictionary_start,
    })
}

impl Sentence {
    fn separator(self) -> bool {
        matches!(self, Self::Cr | Self::Lf | Self::Sep)
    }

    fn ignored(self) -> bool {
        matches!(self, Self::Extend | Self::Format)
    }

    fn terminal(self) -> bool {
        matches!(self, Self::ATerm | Self::STerm)
    }
}

fn sentence_lower_ahead<E>(
    text: &mut Text<impl FnMut(u32) -> Result<Option<u16>, E>>,
    tailoring: SentenceTailoring,
    mut i: u32,
) -> Result<bool, E> {
    use Sentence::*;
    while let Some((cp, next)) = text.at(i)? {
        match tailoring.class(cp) {
            Lower => return Ok(true),
            Upper | OLetter | Cr | Lf | Sep | ATerm | STerm => return Ok(false),
            _ => i = next,
        }
    }
    Ok(false)
}

fn sentence<E>(
    text: &mut Text<impl FnMut(u32) -> Result<Option<u16>, E>>,
    tailoring: SentenceTailoring,
    first: u32,
    mut i: u32,
) -> Result<u32, E> {
    use Sentence::*;
    let mut left = tailoring.class(first);
    let mut before = Other;
    let mut terminal = left.terminal().then_some(left);
    let mut spaced = false;
    while let Some((cp, next)) = text.at(i)? {
        let right = tailoring.class(cp);
        if left.separator() && (left, right) != (Cr, Lf) {
            break;
        }
        if right.ignored() {
            i = next;
            continue;
        }
        if let Some(term) = terminal {
            // SB6–SB11. Test the trailing punctuation and space rules
            // before looking ahead for SB8 so a space run is read once.
            let trailing = !spaced && right == Close || right == Sp || right.separator();
            let abbreviation = left == ATerm
                && (right == Numeric || matches!(before, Lower | Upper) && right == Upper);
            if !(trailing
                || abbreviation
                || matches!(right, SContinue | ATerm | STerm)
                || term == ATerm
                    && (right == Lower
                        || !matches!(right, Upper | OLetter)
                            && sentence_lower_ahead(text, tailoring, next)?))
            {
                break;
            }
            if !trailing {
                terminal = None;
            }
            spaced |= right == Sp;
        }
        if right.terminal() {
            terminal = Some(right);
            spaced = false;
        }
        before = left;
        left = right;
        i = next;
    }
    Ok(i)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(granularity: Granularity, mut data: &[u8]) {
        let mut count = 0;
        while !data.is_empty() {
            let [len, boundaries] = <[u8; 2]>::try_from(&data[..2]).unwrap().map(usize::from);
            let (units, rest) = data[2..].split_at(len * 2);
            let units = units
                .as_chunks::<2>()
                .0
                .iter()
                .copied()
                .map(u16::from_le_bytes)
                .collect::<Vec<_>>();
            let (ends, rest) = rest.split_at(boundaries);
            let mut start = 0;
            for &end in ends {
                let boundary = next_boundary(granularity, SentenceTailoring::Default, start, |i| {
                    Ok::<_, std::convert::Infallible>(units.get(i as usize).copied())
                })
                .unwrap()
                .unwrap();
                assert_eq!(
                    boundary.end,
                    u32::from(end),
                    "{granularity:?} line {count}: {units:x?} at {start}"
                );
                start = boundary.end;
            }
            assert_eq!(start as usize, len);
            count += 1;
            data = rest;
        }
        assert!(count > 250);
    }

    #[test]
    fn unicode_grapheme_break_test() {
        check(
            Granularity::Grapheme,
            include_bytes!("../../data/segment-test-grapheme.bin"),
        );
    }

    #[test]
    fn unicode_word_break_test() {
        check(
            Granularity::Word,
            include_bytes!("../../data/segment-test-word.bin"),
        );
    }

    #[test]
    fn unicode_sentence_break_test() {
        check(
            Granularity::Sentence,
            include_bytes!("../../data/segment-test-sentence.bin"),
        );
    }
}
