pub(super) fn from<'a>(source: &'a str, marker: &str) -> (usize, &'a str) {
    let start = source
        .find(marker)
        .unwrap_or_else(|| panic!("ICU source is missing {marker:?}"));
    (
        source[..start].bytes().filter(|&b| b == b'\n').count(),
        &source[start..],
    )
}

/// Reads a pinned C or Java table. The markers locate the declaration, not its data.
pub(super) fn table(source: &str, marker: &str) -> Vec<(usize, String)> {
    let (start, source) = from(source, marker);
    let (declaration, values) = source.split_once('{').unwrap();
    let (values, _) = values.split_once("};").unwrap();
    let offset = start + declaration.bytes().filter(|&b| b == b'\n').count() + 1;
    let rows: Vec<_> = without_block_comments(values)
        .lines()
        .enumerate()
        .filter_map(|(i, row)| {
            let row = row.split("//").next().unwrap().trim().trim_end_matches(',');
            (!row.is_empty()).then(|| (i + offset, row.to_owned()))
        })
        .collect();
    assert!(!rows.is_empty(), "ICU table {marker:?} has no rows");
    rows
}

fn without_block_comments(mut source: &str) -> String {
    let mut code = String::new();
    while let Some((before, after)) = source.split_once("/*") {
        let (comment, after) = after.split_once("*/").unwrap();
        code.push_str(before);
        code.extend(comment.chars().filter(|&c| c == '\n'));
        source = after;
    }
    code.push_str(source);
    code
}

pub(super) fn quoted(mut source: &str) -> Vec<Vec<u16>> {
    let mut values = Vec::new();
    while let Some((_, rest)) = source.split_once('"') {
        source = rest;
        let mut value = Vec::new();
        loop {
            let ch = source
                .chars()
                .next()
                .expect("unterminated ICU string literal");
            source = &source[ch.len_utf8()..];
            let cp = match ch {
                '"' => break,
                '\\' => {
                    let (kind, rest) = source.split_at(1);
                    source = rest;
                    match kind {
                        "u" | "U" | "x" => {
                            let size = match kind {
                                "u" => 4,
                                "U" => 8,
                                _ => 2,
                            };
                            let (hex, rest) = source.split_at(size);
                            source = rest;
                            u32::from_str_radix(hex, 16).unwrap()
                        }
                        "r" => 13,
                        "n" => 10,
                        "t" => 9,
                        "\\" | "\"" | "'" => u32::from(kind.as_bytes()[0]),
                        _ => panic!("unknown escape \\{kind} in ICU string"),
                    }
                }
                _ => ch as u32,
            };
            if cp <= 0xffff {
                value.push(cp as u16);
            } else {
                value.extend_from_slice(char::from_u32(cp).unwrap().encode_utf16(&mut [0; 2]));
            }
        }
        values.push(value);
    }
    values
}

pub(super) fn resource<'a>(source: &'a str, marker: &str) -> (usize, &'a str) {
    let (line, rest) = from(source, marker);
    let (header, rest) = rest.split_once('{').unwrap();
    (
        line + header.bytes().filter(|&b| b == b'\n').count(),
        resource_body(rest).0,
    )
}

pub(super) fn resource_entries(source: &str, mut line: usize) -> Vec<(usize, &str, &str)> {
    let mut rest = source;
    let mut entries = Vec::new();
    while !rest.trim().is_empty() {
        let (header, body) = rest.split_once('{').unwrap();
        let (data, tail) = resource_body(body);
        line += header.bytes().filter(|&b| b == b'\n').count();
        entries.push((line + 1, header.trim().trim_matches('"'), data));
        line += data.bytes().filter(|&b| b == b'\n').count();
        rest = tail;
    }
    entries
}

fn resource_body(source: &str) -> (&str, &str) {
    let mut depth = 1;
    let mut quoted = false;
    let mut bytes = source.bytes().enumerate();
    while let Some((i, b)) = bytes.next() {
        match b {
            b'\\' if quoted => {
                bytes.next();
            }
            b'"' => quoted = !quoted,
            b'{' if !quoted => depth += 1,
            b'}' if !quoted => {
                depth -= 1;
                if depth == 0 {
                    return (&source[..i], &source[i + 1..]);
                }
            }
            _ => {}
        }
    }
    panic!("unclosed ICU resource block");
}

pub(super) fn uchar(value: &str) -> Vec<u16> {
    let value = value
        .trim()
        .strip_prefix('{')
        .unwrap()
        .strip_suffix('}')
        .unwrap();
    value
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|v| {
            v.strip_prefix("0x").map_or_else(
                || v.parse().unwrap(),
                |hex| u16::from_str_radix(hex, 16).unwrap(),
            )
        })
        .take_while(|&unit| unit != 0)
        .collect()
}
