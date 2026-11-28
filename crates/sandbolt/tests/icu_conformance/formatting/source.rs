// The resource reader follows Ekuma's 0BSD ICU fixture adapters.

#[derive(Default)]
pub(super) struct Options(pub(super) std::collections::BTreeMap<&'static str, String>);

impl Options {
    pub(super) fn text(&mut self, key: &'static str, value: &str) {
        self.0.insert(key, format!("{value:?}"));
    }

    pub(super) fn raw(&mut self, key: &'static str, value: impl ToString) {
        self.0.insert(key, value.to_string());
    }

    pub(super) fn has(&self, key: &str) -> bool {
        self.0.contains_key(key)
    }

    pub(super) fn json(&self) -> String {
        use std::fmt::Write;

        let mut json = String::from("{");
        for (i, (key, value)) in self.0.iter().enumerate() {
            if i != 0 {
                json.push(',');
            }
            write!(json, "{key:?}:{value}").unwrap();
        }
        json.push('}');
        json
    }
}

pub(super) fn lines(source: &str) -> impl Iterator<Item = (usize, &str)> {
    source
        .trim_start_matches('\u{feff}')
        .lines()
        .enumerate()
        .map(|(i, row)| (i + 1, row))
}

#[derive(Debug)]
pub(super) struct Resource<'a> {
    pub name: &'a str,
    pub line: usize,
    pub values: Vec<&'a str>,
    pub children: Vec<Resource<'a>>,
}

impl<'a> Resource<'a> {
    pub(super) fn child(&self, name: &str) -> &Self {
        self.find(name)
            .unwrap_or_else(|| panic!("line {}: no {name} in {}", self.line, self.name))
    }

    pub(super) fn find(&self, name: &str) -> Option<&Self> {
        self.children.iter().find(|child| child.name == name)
    }
}

#[derive(PartialEq)]
enum Token<'a> {
    Word(&'a str),
    String(&'a str),
    Open,
    Close,
    Comma,
}

struct Tokens<'a> {
    rest: &'a str,
    line: usize,
}

impl<'a> Tokens<'a> {
    fn take(&mut self, n: usize) -> &'a str {
        let (prefix, rest) = self.rest.split_at(n);
        self.rest = rest;
        self.line += prefix.bytes().filter(|&c| c == b'\n').count();
        prefix
    }
}

impl<'a> Iterator for Tokens<'a> {
    type Item = (usize, Token<'a>);

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            self.take(self.rest.len() - self.rest.trim_start().len());
            if self.rest.starts_with("//") {
                self.take(self.rest.find('\n').unwrap_or(self.rest.len()));
            } else if self.rest.starts_with("/*") {
                self.take(self.rest.find("*/").expect("unclosed ICU comment") + 2);
            } else {
                break;
            }
        }
        let line = self.line;
        let token = match self.rest.as_bytes().first()? {
            b'{' | b'}' | b',' => match self.take(1) {
                "{" => Token::Open,
                "}" => Token::Close,
                _ => Token::Comma,
            },
            b'"' => {
                let mut escaped = false;
                let end = self
                    .rest
                    .as_bytes()
                    .iter()
                    .enumerate()
                    .skip(1)
                    .find_map(|(i, &c)| {
                        if escaped {
                            escaped = false;
                        } else if c == b'\\' {
                            escaped = true;
                        } else if c == b'"' {
                            return Some(i);
                        }
                        None
                    })
                    .expect("unclosed ICU string");
                Token::String(&self.take(end + 1)[1..end])
            }
            _ => {
                let end = self
                    .rest
                    .find(|c: char| c.is_whitespace() || "{},".contains(c))
                    .unwrap_or(self.rest.len());
                Token::Word(self.take(end))
            }
        };
        Some((line, token))
    }
}

#[derive(Clone, Copy)]
pub(super) struct Row<'a> {
    pub line: usize,
    pub text: &'a str,
}

pub(super) struct Source<'a>(Vec<Row<'a>>);

impl<'a> Source<'a> {
    pub(super) fn new(source: &'a str) -> Self {
        Self(
            lines(source)
                .map(|(line, row)| Row {
                    line,
                    text: row
                        .split_once("//")
                        .map_or(row, |(prefix, _)| prefix)
                        .trim(),
                })
                .collect(),
        )
    }

    pub(super) fn rows(&self) -> &[Row<'a>] {
        &self.0
    }

    pub(super) fn from(&self, marker: &str) -> &[Row<'a>] {
        from(self.rows(), marker)
    }

    pub(super) fn table(&self, marker: &str) -> Vec<Row<'a>> {
        table(self.rows(), marker)
    }
}

pub(super) fn from<'a, 'b>(rows: &'a [Row<'b>], marker: &str) -> &'a [Row<'b>] {
    let i = rows
        .iter()
        .position(|row| row.text.contains(marker))
        .unwrap_or_else(|| panic!("missing ICU fixture marker {marker:?}"));
    &rows[i..]
}

pub(super) fn table<'a>(rows: &[Row<'a>], marker: &str) -> Vec<Row<'a>> {
    let mut result = Vec::new();
    for row in &from(rows, marker)[1..] {
        let (text, end) = row
            .text
            .split_once("};")
            .map_or((row.text, false), |(prefix, _)| (prefix.trim(), true));
        if !matches!(text, "" | "{") && !text.starts_with('#') {
            result.push(Row {
                line: row.line,
                text,
            });
        }
        if end {
            return result;
        }
    }
    panic!("unterminated ICU fixture table {marker:?}")
}

pub(super) fn columns(text: &str, count: usize) -> Vec<&str> {
    let source = text.trim_matches(['{', '}', ',', ' ']);
    let mut start = 0;
    let mut result = Vec::new();
    scan(source, |start_quote, end| {
        for (i, _) in source[start..start_quote].match_indices(',') {
            result.push(i + start);
        }
        start = end;
    });
    result.extend(source[start..].match_indices(',').map(|(i, _)| i + start));
    let mut end = 0;
    let values: Vec<_> = result
        .into_iter()
        .chain(std::iter::once(source.len()))
        .map(|comma| {
            let value = source[end..comma].trim();
            end = comma + 1;
            value
        })
        .collect();
    assert_eq!(values.len(), count, "wrong number of fields in {text:?}");
    values
}

fn scan(text: &str, mut visit: impl FnMut(usize, usize)) {
    let mut quoted = None;
    let mut escaped = false;
    for (i, c) in text.char_indices() {
        if let Some(start) = quoted {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                visit(start, i + 1);
                quoted = None;
            }
        } else if c == '"' {
            quoted = Some(i);
        }
    }
    assert!(quoted.is_none(), "unclosed string in {text:?}");
}

pub(super) fn literals(text: &str) -> Vec<String> {
    let mut values = Vec::new();
    scan(text, |lo, hi| {
        let mut units = Vec::new();
        let mut chars = text[lo + 1..hi - 1].chars();
        while let Some(mut c) = chars.next() {
            if c == '\\' {
                c = chars.next().unwrap();
                // ICU's char* cases also pass the compiled literal to unescape.
                if c == '\\' && chars.as_str().starts_with('u') {
                    c = chars.next().unwrap();
                }
                match c {
                    'u' => {
                        let hex: String = chars.by_ref().take(4).collect();
                        assert_eq!(hex.len(), 4);
                        units.push(u16::from_str_radix(&hex, 16).unwrap());
                        continue;
                    }
                    'n' => c = '\n',
                    '\\' | '"' | '\'' => (),
                    _ => panic!("unmapped fixture escape \\{c} in {text:?}"),
                }
            }
            units.extend_from_slice(c.encode_utf16(&mut [0; 2]));
        }
        values.push(String::from_utf16(&units).unwrap());
    });
    values
}

pub(super) fn uchars(text: &str) -> String {
    let initializer = text.split_once('{').unwrap().1.split_once('}').unwrap().0;
    let chars = initializer
        .split(',')
        .map(str::trim)
        .map(|unit| {
            unit.strip_prefix("0x")
                .map_or_else(|| unit.parse::<u16>(), |unit| u16::from_str_radix(unit, 16))
                .unwrap()
        })
        .take_while(|&unit| unit != 0)
        .collect::<Vec<_>>();
    String::from_utf16(&chars).unwrap()
}

pub(super) fn literal(text: &str) -> String {
    let tokens = literals(text);
    assert!(!tokens.is_empty(), "missing string in {text:?}");
    tokens.concat()
}

#[derive(Clone, Copy)]
pub(super) struct Span<'a> {
    pub label: &'a str,
    pub start: usize,
    pub end: usize,
}

// ICU field offsets and endpoint spans count UTF-16 code units. A nested
// field such as a grouping separator takes precedence over its parent.
pub(super) fn positioned_parts(
    text: &[u16],
    fields: &[Span<'_>],
    sources: Option<&[Span<'_>]>,
) -> String {
    let mut bounds = vec![0, text.len()];
    for span in fields.iter().chain(sources.into_iter().flatten()) {
        assert!(span.start < span.end && span.end <= text.len());
        bounds.extend([span.start, span.end]);
    }
    bounds.sort_unstable();
    bounds.dedup();
    bounds
        .windows(2)
        .map(|pair| {
            let (start, end) = (pair[0], pair[1]);
            let covers = |span: &&Span<'_>| span.start <= start && end <= span.end;
            let kind = fields
                .iter()
                .filter(covers)
                .min_by_key(|s| s.end - s.start)
                .map_or("literal", |s| s.label);
            let value = String::from_utf16(&text[start..end]).unwrap();
            if let Some(sources) = sources {
                let source = sources.iter().find(covers).map_or("shared", |s| s.label);
                format!("{source} {kind} {value}")
            } else {
                format!("{kind} {value}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub(super) fn number_field(field: &str, units: &[u16]) -> &'static str {
    match field {
        "UNUM_SIGN_FIELD" if units == [u16::from(b'-')] => "minusSign",
        "UNUM_SIGN_FIELD" if units == [u16::from(b'+')] => "plusSign",
        "UNUM_FRACTION_FIELD" => "fraction",
        "UNUM_CURRENCY_FIELD" => "currency",
        "UNUM_DECIMAL_SEPARATOR_FIELD" => "decimal",
        "UNUM_EXPONENT_SYMBOL_FIELD" => "exponentSeparator",
        "UNUM_EXPONENT_SIGN_FIELD" => "exponentMinusSign",
        "UNUM_EXPONENT_FIELD" => "exponentInteger",
        "UNUM_MEASURE_UNIT_FIELD" | "DecimalFormat::kMeasureUnitField" => "unit",
        "UNUM_INTEGER_FIELD" => "integer",
        "UNUM_COMPACT_FIELD" => "compact",
        "UNUM_GROUPING_SEPARATOR_FIELD" => "group",
        "UNUM_APPROXIMATELY_SIGN_FIELD" => "approximatelySign",
        _ => panic!("unknown ICU number field {field}"),
    }
}

pub(super) fn resource(source: &str) -> Resource<'_> {
    fn body<'a>(
        name: &'a str,
        line: usize,
        tokens: &mut std::iter::Peekable<Tokens<'a>>,
    ) -> Resource<'a> {
        let mut resource = Resource {
            name,
            line,
            values: Vec::new(),
            children: Vec::new(),
        };
        loop {
            match tokens
                .next()
                .unwrap_or_else(|| panic!("unclosed ICU resource {name} at line {line}"))
            {
                (_, Token::Close) => return resource,
                (_, Token::Comma) => (),
                (line, Token::Open) => resource.children.push(body("", line, tokens)),
                (line, Token::Word(value) | Token::String(value)) => {
                    if tokens.next_if(|(_, token)| *token == Token::Open).is_some() {
                        resource.children.push(body(value, line, tokens));
                    } else {
                        resource.values.push(value);
                    }
                }
            }
        }
    }

    let mut tokens = Tokens {
        rest: source.trim_start_matches('\u{feff}'),
        line: 1,
    }
    .peekable();
    let (line, name) = match tokens.next() {
        Some((line, Token::Word(name) | Token::String(name))) => (line, name),
        _ => panic!("expected a named ICU resource"),
    };
    assert!(tokens.next_if(|(_, token)| *token == Token::Open).is_some());
    let root = body(name, line, &mut tokens);
    assert!(tokens.next().is_none(), "trailing ICU resource tokens");
    root
}
