// The fixture mappings come from Ekuma's ICU adapters (0BSD).
use std::collections::HashMap;
use std::fmt::Write;

use sandbolt::{JsEngine, Persistent};

use super::runner::{Group, Release, Suite, call, engine, function, rows};

const FIXTURES: &str = "icu4c/source/test/testdata/";

pub(super) fn register(suite: &mut Suite) {
    suite.add(Release::Unicode17, "GraphemeBreakTest.txt", |group| {
        unicode(group, "GraphemeBreakTest.txt", "grapheme");
    });
    suite.add(Release::Unicode17, "WordBreakTest.txt", |group| {
        unicode(group, "WordBreakTest.txt", "word");
    });
    suite.add(Release::Unicode17, "SentenceBreakTest.txt", |group| {
        unicode(group, "SentenceBreakTest.txt", "sentence");
    });
    suite.add(Release::Unicode17, "emoji-test.txt", emoji);
    suite.add(Release::Unicode17, "rbbitst.txt", rbbi);
}

struct Segmenter {
    check: Persistent,
    engine: JsEngine,
}

impl Segmenter {
    fn new() -> Self {
        let mut engine = engine();
        let check = function(
            &mut engine,
            r#"(locale, granularity, points, status) => {
            const input = String.fromCodePoint(...points.split(' ').filter(Boolean).map(cp => parseInt(cp, 16)));
            const segments = new Intl.Segmenter(locale, {granularity}).segment(input);
            const boundaries = [];
            let offset = 0;
            for (const record of segments) {
                const {segment, index, input: original, isWordLike} = record;
                if (index !== offset || segment.length === 0 || original !== input ||
                    segment !== input.slice(index, index + segment.length)) {
                    return 'Bad iterator record at ' + offset;
                }
                if (granularity === 'word' ? typeof isWordLike !== 'boolean' : 'isWordLike' in record) {
                    return 'Bad word status at ' + offset;
                }
                offset += segment.length;
                boundaries.push(status === 'word' ? offset + ':' + Number(isWordLike) : offset);
                for (const i of new Set([index, offset - 1])) {
                    const lookup = segments.containing(i);
                    if (!lookup || lookup.index !== index || lookup.segment !== segment ||
                        lookup.input !== input || lookup.isWordLike !== isWordLike) {
                        return 'Bad containing record at ' + i;
                    }
                }
            }
            if (offset !== input.length || segments.containing(-1) !== undefined ||
                segments.containing(input.length) !== undefined) {
                return 'Bad final boundary';
            }
            return boundaries.join(',');
        }"#,
        );
        Self { check, engine }
    }

    fn run(&mut self, locale: &str, mode: &str, points: &str, status: bool) -> String {
        call(
            &mut self.engine,
            &self.check,
            &[locale, mode, points, if status { "word" } else { "" }],
        )
    }
}

fn width(cp: &str) -> usize {
    if u32::from_str_radix(cp, 16).unwrap() > 0xffff {
        2
    } else {
        1
    }
}

fn unicode(group: &mut Group, name: &str, mode: &str) {
    let mut segmenter = Segmenter::new();
    for (line, row) in rows(&group.fixture(&format!("{FIXTURES}{name}"))) {
        let mut fields = row.split_ascii_whitespace();
        assert_eq!(fields.next(), Some("÷"), "line {line}");
        let mut offset = 0;
        let mut points = Vec::new();
        let mut boundaries = Vec::new();
        while let Some(cp) = fields.next() {
            points.push(cp);
            offset += width(cp);
            match fields.next() {
                Some("÷") => boundaries.push(offset.to_string()),
                Some("×") => {}
                _ => panic!("line {line} missing a boundary marker"),
            }
        }
        assert_eq!(boundaries.last(), Some(&offset.to_string()), "line {line}");
        let got = segmenter.run("en", mode, &points.join(" "), false);
        group.compare(line, boundaries.join(","), got);
    }
}

fn rbbi(group: &mut Group) {
    let unicode_data = group.fixture("icu4c/source/data/unidata/UnicodeData.txt");
    let names: HashMap<&str, u32> = unicode_data
        .lines()
        .filter_map(|row| {
            let (cp, rest) = row.split_once(';').unwrap();
            let (name, _) = rest.split_once(';').unwrap();
            (!name.starts_with('<')).then(|| (name, u32::from_str_radix(cp, 16).unwrap()))
        })
        .collect();
    let fixture = group
        .fixture(&format!("{FIXTURES}rbbitst.txt"))
        .replace("\r\n", "\n");
    let mut source = Source {
        rest: fixture.trim_start_matches('\u{feff}'),
        line: 1,
        column: 0,
    };
    let mut segmenter = Segmenter::new();
    let mut locale = "und".to_owned();
    let mut selected = locale.clone();
    let mut mode = "";
    let mut excluded = None;
    while let Some(ch) = source.rest.chars().next() {
        if ch.is_whitespace() {
            source.take(ch.len_utf8());
            continue;
        }
        if ch == '#' {
            source.comment();
            continue;
        }
        let line = source.line;
        let (tag, _) = source
            .rest
            .strip_prefix('<')
            .and_then(|rest| rest.split_once('>'))
            .unwrap_or_else(|| panic!("rbbitst.txt:{line} needs a directive"));
        source.take(tag.len() + 2);
        match tag {
            "data" => {
                if let Some(reason) = excluded {
                    group.exclude(reason);
                    source.until("</data>");
                    continue;
                }
                assert!(!mode.is_empty(), "rbbitst.txt:{line} has no break mode");
                let word = mode == "word";
                let (points, want) = source.segments(&names, word);
                let got = segmenter.run(&selected, mode, &points, word);
                group.compare(line, want, got);
            }
            "rules" => {
                source.until("</rules>");
                excluded = Some("Custom ICU break rules");
            }
            "badrules" => {
                source.until("</badrules>");
                group.exclude("ICU rule-rejection test");
            }
            "char" | "word" | "sent" | "line" | "lineML" | "title" => {
                selected.clone_from(&locale);
                (mode, excluded) = match tag {
                    "char" => ("grapheme", None),
                    "word" => ("word", None),
                    "sent" if selected.ends_with("-u-ss-standard") => {
                        ("sentence", Some("ICU sentence-break suppression"))
                    }
                    "sent" => ("sentence", None),
                    "title" => ("", Some("Title breaking has no Intl.Segmenter granularity")),
                    _ => ("", Some("Line breaking has no Intl.Segmenter granularity")),
                };
            }
            _ => {
                let tag = tag
                    .strip_prefix("locale ")
                    .unwrap_or_else(|| panic!("rbbitst.txt:{line}: unknown directive {tag}"));
                locale = match tag.trim() {
                    "root" => "und".to_owned(),
                    "en_US_POSIX" => "en-US-u-va-posix".to_owned(),
                    tag => {
                        let (base, keyword) = tag.split_once('@').unwrap_or((tag, ""));
                        let mut tag = base.replace('_', "-");
                        if !keyword.is_empty() {
                            tag.push_str("-u-");
                            tag.push_str(&keyword.replace('=', "-"));
                        }
                        tag
                    }
                };
            }
        }
    }
}

struct Source<'a> {
    rest: &'a str,
    line: usize,
    column: usize,
}

impl Source<'_> {
    fn take(&mut self, bytes: usize) {
        let (taken, rest) = self.rest.split_at(bytes);
        self.rest = rest;
        for ch in taken.chars() {
            if ch == '\n' {
                self.line += 1;
                self.column = 0;
            } else {
                self.column += ch.len_utf16();
            }
        }
    }

    fn until(&mut self, end: &str) {
        let bytes = self
            .rest
            .find(end)
            .unwrap_or_else(|| panic!("rbbitst.txt:{} missing {end}", self.line));
        self.take(bytes + end.len());
    }

    fn comment(&mut self) {
        self.take(self.rest.find('\n').map_or(self.rest.len(), |n| n + 1));
    }

    fn segments(&mut self, names: &HashMap<&str, u32>, word: bool) -> (String, String) {
        let mut points = String::new();
        let mut breaks = Vec::new();
        let mut offset = 0;
        while !self.rest.starts_with("</data>") {
            let ch = self.rest.chars().next().unwrap();
            let (cp, bytes) = match ch {
                '#' if self.column == 1 => {
                    self.comment();
                    continue;
                }
                '•' | '<' => {
                    let (status, bytes) = if ch == '<' {
                        let (digits, _) = self.rest[1..].split_once('>').unwrap();
                        (
                            digits.trim().parse::<u16>().unwrap_or_else(|_| {
                                assert!(digits.trim().is_empty());
                                0
                            }),
                            digits.len() + 2,
                        )
                    } else {
                        (0, ch.len_utf8())
                    };
                    if breaks.last().is_some_and(|&(prev, _)| prev == offset) {
                        assert!(self.rest.starts_with("<>"));
                        breaks.pop();
                    }
                    breaks.push((offset, status));
                    self.take(bytes);
                    continue;
                }
                '\\' if self.rest.starts_with("\\\n") => {
                    self.take(2);
                    self.column = 1;
                    continue;
                }
                '\\' => self.escape(names),
                _ => (ch as u32, ch.len_utf8()),
            };
            write!(points, "{cp:x} ").unwrap();
            offset += if cp > 0xffff { 2 } else { 1 };
            self.take(bytes);
        }
        self.take("</data>".len());
        assert_eq!(
            breaks.first().map(|&(offset, _)| offset),
            Some(0),
            "line {}",
            self.line
        );
        assert_eq!(
            breaks.last().map(|&(offset, _)| offset),
            Some(offset),
            "line {}",
            self.line
        );
        let want = breaks
            .into_iter()
            .skip(1)
            .map(|(offset, code)| {
                if word {
                    assert!(code < 500);
                    format!("{offset}:{}", u8::from(code >= 100))
                } else {
                    offset.to_string()
                }
            })
            .collect::<Vec<_>>()
            .join(",");
        (points, want)
    }

    fn escape(&self, names: &HashMap<&str, u32>) -> (u32, usize) {
        let raw = &self.rest[1..];
        if let Some(rest) = raw.strip_prefix("N{") {
            let (name, _) = rest.split_once('}').unwrap();
            return (names[name], name.len() + 4);
        }
        let ch = raw.chars().next().unwrap();
        match ch {
            'u' | 'U' => {
                let end = if ch == 'u' { 5 } else { 9 };
                (u32::from_str_radix(&raw[1..end], 16).unwrap(), end + 1)
            }
            'n' => (10, 2),
            'r' => (13, 2),
            't' => (9, 2),
            _ => {
                assert!(
                    !ch.is_alphanumeric(),
                    "line {} has an unknown escape {ch}",
                    self.line
                );
                (ch as u32, ch.len_utf8() + 1)
            }
        }
    }
}

fn emoji(group: &mut Group) {
    let mut segmenter = Segmenter::new();
    for (line, row) in rows(&group.fixture(&format!("{FIXTURES}emoji-test.txt"))) {
        let (points, _) = row.split_once(';').unwrap();
        let length: usize = points.split_ascii_whitespace().map(width).sum();
        if length == 1 {
            group.exclude("ICU only checks emoji longer than one UTF-16 unit");
            continue;
        }
        let want = length.to_string();
        let points = points.trim();
        let got = [
            segmenter.run("en", "grapheme", points, false),
            segmenter.run("en", "word", points, false),
        ];
        group.compare(line, [&want, &want], got.each_ref());
    }
}
