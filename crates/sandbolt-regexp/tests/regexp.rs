use sandbolt_regexp::{
    CompiledRegExp, EscapeError, RegExpError, RegExpFlags as F, RegExpHost, RegExpInput,
    UnlimitedRegExpHost, check, check_bytecode, compile, exec, exec_single_within,
    exec_spans_within, parse_escape, visit_spans_within,
};

type Span = Option<(usize, usize)>;

fn compiled(pattern: &[u8], flags: u16) -> CompiledRegExp {
    let re = compile(pattern, F(flags), &mut UnlimitedRegExpHost).unwrap();
    check_bytecode(re.bytecode()).unwrap();
    re
}

fn captures(pattern: &[u8], flags: u16, input: RegExpInput<'_>, start: usize) -> Option<Vec<Span>> {
    exec(
        &compiled(pattern, flags),
        input,
        start,
        &mut UnlimitedRegExpHost,
    )
    .unwrap()
    .map(|m| m.captures)
}

fn ascii(pattern: &str, subject: &str) -> Option<Vec<Span>> {
    captures(
        pattern.as_bytes(),
        0,
        RegExpInput::Latin1(subject.as_bytes()),
        0,
    )
}

#[test]
fn alternation_and_empty_alternatives() {
    assert_eq!(ascii("a|ab|b", "xab"), Some(vec![Some((1, 2))]));
    assert_eq!(
        ascii("^(a|ab|b)c$", "abc"),
        Some(vec![Some((0, 3)), Some((0, 2))])
    );
    assert_eq!(
        ascii("^(a||b)c$", "c"),
        Some(vec![Some((0, 1)), Some((0, 0))])
    );
    assert_eq!(
        ascii("^((b)|(c))$", "c"),
        Some(vec![Some((0, 1)), Some((0, 1)), None, Some((0, 1))])
    );
}

#[test]
fn group_names_make_a_class_k_escape_an_error() {
    assert_eq!(ascii(r"[\k]", "k"), Some(vec![Some((0, 1))]));
    assert_eq!(ascii(r"\k<a>[\k]", "k<a>k"), Some(vec![Some((0, 5))]));
    for pattern in [
        r"[\k](?<a>)",
        r"(?<a>)[\k]",
        r"(?<a>x)[a-\k]",
        r"[\k<a>](?<a>)",
    ] {
        assert!(
            matches!(
                compile(pattern.as_bytes(), F(0), &mut UnlimitedRegExpHost),
                Err(RegExpError::Syntax(_))
            ),
            "{pattern}"
        );
    }
}

#[test]
fn repeated_capture_names_require_distinct_alternatives_of_one_disjunction() {
    for pattern in [
        "(?<a>x)(?:y|(?<a>z))",
        "(?<a>x|(?<a>y))",
        "(?:(?<a>x)|y)(?:q|(?<a>z))",
    ] {
        assert!(
            matches!(
                compile(pattern.as_bytes(), F(0), &mut UnlimitedRegExpHost),
                Err(RegExpError::Syntax(_))
            ),
            "{pattern}"
        );
    }
    let pattern = "^(?:(?<a>x)|(?:(?<a>y)|z))$";
    assert_eq!(
        ascii(pattern, "x"),
        Some(vec![Some((0, 1)), Some((0, 1)), None])
    );
    assert_eq!(
        ascii(pattern, "y"),
        Some(vec![Some((0, 1)), None, Some((0, 1))])
    );
    // More alternatives than a byte counts, all with one name.
    let pattern = format!(r"^(?:{}(?<x>b))\k<x>$", "(?<x>a)|".repeat(270));
    let found = ascii(&pattern, "bb").unwrap();
    assert_eq!(found.len(), 272);
    assert_eq!(found[271], Some((0, 1)));
    assert!(found[1..271].iter().all(Option::is_none));
    let pattern: String = (0..0x2000).map(|i| format!("(?<a{i}>)|")).collect();
    assert!(ascii(&format!("{pattern}(?<b>)"), "xxx").is_some());
}

/// A pattern as a tree, to tell which repeated names the spec allows.
enum Node {
    Char,
    Group {
        name: Option<char>,
        alternatives: Vec<Vec<Node>>,
    },
}

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }
}

fn random_alternatives(rng: &mut Rng, depth: u32) -> Vec<Vec<Node>> {
    (0..=rng.below(2))
        .map(|_| {
            (0..=rng.below(2))
                .map(|_| {
                    if depth == 0 || rng.below(3) == 0 {
                        Node::Char
                    } else {
                        Node::Group {
                            name: [None, Some('a'), Some('b')][rng.below(3) as usize],
                            alternatives: random_alternatives(rng, depth - 1),
                        }
                    }
                })
                .collect()
        })
        .collect()
}

fn render(alternatives: &[Vec<Node>], out: &mut String) {
    for (i, sequence) in alternatives.iter().enumerate() {
        if i != 0 {
            out.push('|');
        }
        for node in sequence {
            match node {
                Node::Char => out.push('x'),
                Node::Group { name, alternatives } => {
                    match name {
                        Some(name) => out.push_str(&format!("(?<{name}>")),
                        None => out.push_str("(?:"),
                    }
                    render(alternatives, out);
                    out.push(')');
                }
            }
        }
    }
}

/// Records each named group's name and path. Each level gives the
/// disjunction's position in pattern order and the alternative taken.
fn named_paths(
    alternatives: &[Vec<Node>],
    path: &mut Vec<(usize, usize)>,
    next: &mut usize,
    out: &mut Vec<(char, Vec<(usize, usize)>)>,
) {
    let id = *next;
    *next += 1;
    for (alternative, sequence) in alternatives.iter().enumerate() {
        path.push((id, alternative));
        for node in sequence {
            if let Node::Group { name, alternatives } = node {
                if let Some(name) = name {
                    out.push((*name, path.clone()));
                }
                named_paths(alternatives, path, next, out);
            }
        }
        path.pop();
    }
}

#[test]
fn repeated_names_follow_the_spec_on_random_patterns() {
    let mut rng = Rng(0x2545_f491_4f6c_dd1d);
    let (mut valid, mut invalid) = (0, 0);
    for _ in 0..20_000 {
        let tree = random_alternatives(&mut rng, 3);
        let mut pattern = String::new();
        render(&tree, &mut pattern);
        let mut groups = Vec::new();
        named_paths(&tree, &mut Vec::new(), &mut 0, &mut groups);
        // Two groups with one name may both take part in a match unless
        // they lie in different alternatives of one disjunction.
        let exclusive = |a: &[(usize, usize)], b: &[(usize, usize)]| {
            a.iter()
                .zip(b)
                .find(|(x, y)| x != y)
                .is_some_and(|(x, y)| x.0 == y.0)
        };
        let allowed = groups.iter().enumerate().all(|(i, (name, path))| {
            groups[..i]
                .iter()
                .all(|(other, earlier)| other != name || exclusive(earlier, path))
        });
        let result = compile(pattern.as_bytes(), F(0), &mut UnlimitedRegExpHost);
        assert_eq!(result.is_ok(), allowed, "{pattern}");
        if allowed {
            valid += 1;
        } else {
            assert_eq!(
                result,
                Err(RegExpError::Syntax("duplicate group name".into())),
                "{pattern}"
            );
            invalid += 1;
        }
    }
    assert!(
        valid > 5_000 && invalid > 5_000,
        "{valid} valid, {invalid} invalid"
    );
}

#[test]
fn greedy_lazy_and_counted_repeats() {
    assert_eq!(
        ascii("(a{2,4})(a+?)", "aaaaaaa"),
        Some(vec![Some((0, 5)), Some((0, 4)), Some((4, 5))])
    );
    assert_eq!(
        ascii("(a{0,4}?)(a{2})", "aaaaaaa"),
        Some(vec![Some((0, 2)), Some((0, 0)), Some((0, 2))])
    );
    assert_eq!(ascii("^a{0,3}a$", "aaaa"), Some(vec![Some((0, 4))]));
    assert_eq!(ascii("^a{0,3}a$", "aaaaa"), None);
    assert_eq!(ascii("^a{2,}a$", "aaa"), Some(vec![Some((0, 3))]));
    assert_eq!(
        ascii("^(a{3}){2}$", "aaaaaa"),
        Some(vec![Some((0, 6)), Some((3, 6))])
    );
    assert_eq!(ascii("^(a){0}a$", "a"), Some(vec![Some((0, 1)), None]));
}

#[test]
fn capture_reset_and_zero_advance() {
    assert_eq!(
        ascii("(a(b)?)+", "aba"),
        Some(vec![Some((0, 3)), Some((2, 3)), None])
    );
    assert_eq!(
        ascii("(a|(b))*", "ba"),
        Some(vec![Some((0, 2)), Some((1, 2)), None])
    );
    assert_eq!(ascii("(a?)*", ""), Some(vec![Some((0, 0)), None]));
    assert_eq!(
        ascii("(?:()){2,4}", ""),
        Some(vec![Some((0, 0)), Some((0, 0))])
    );
    assert_eq!(ascii("(a?)?", ""), Some(vec![Some((0, 0)), None]));
    assert_eq!(ascii("(a?){1}", ""), Some(vec![Some((0, 0)), Some((0, 0))]));
    assert_eq!(ascii("(?=(a))*a", "a"), Some(vec![Some((0, 1)), None]));
}

#[test]
fn lookaround_and_capture_rollback() {
    assert_eq!(
        ascii("(?<=((?:a|b)+)(b+c))$", "abbc"),
        Some(vec![Some((4, 4)), Some((0, 1)), Some((1, 4))])
    );
    assert_eq!(ascii("(?<!ab)c", "abcxc"), Some(vec![Some((4, 5))]));
    assert_eq!(ascii("(?=(a|ab))\\1c", "abc"), None);
    assert_eq!(
        ascii("(?=(a))\\1", "a"),
        Some(vec![Some((0, 1)), Some((0, 1))])
    );
    assert_eq!(ascii("(?=(a))b|a", "a"), Some(vec![Some((0, 1)), None]));
    assert_eq!(
        ascii("^(?=(a+))a*a$", "aaaa"),
        Some(vec![Some((0, 4)), Some((0, 4))])
    );
    assert_eq!(
        ascii("^(?!(a+)b)a+c$", "aaac"),
        Some(vec![Some((0, 4)), None])
    );
    assert_eq!(ascii("(?!(a)b)a", "a"), Some(vec![Some((0, 1)), None]));
    assert_eq!(
        ascii("(?=(?!(b))(a))a", "a"),
        Some(vec![Some((0, 1)), None, Some((0, 1))])
    );
    assert_eq!(
        ascii("(?<=\\1(a))b", "aab"),
        Some(vec![Some((2, 3)), Some((1, 2))])
    );
    assert_eq!(
        ascii("(?<=(a(?=b))b)c", "abc"),
        Some(vec![Some((2, 3)), Some((0, 1))])
    );
}

#[test]
fn backreferences_and_group_names() {
    assert_eq!(ascii(r"^(a)?b\1$", "b"), Some(vec![Some((0, 1)), None]));
    assert_eq!(
        ascii(r"^\1(a)$", "a"),
        Some(vec![Some((0, 1)), Some((0, 1))])
    );
    assert_eq!(
        ascii(r"(?<x>a)|(?<x>b)\k<x>", "bb"),
        Some(vec![Some((0, 2)), None, Some((0, 1))])
    );
    assert_eq!(
        ascii(r"\k<x>(?<x>a)", "a"),
        Some(vec![Some((0, 1)), Some((0, 1))])
    );
    assert_eq!(
        ascii(r"(?<\u0078>a)\k<x>", "aa"),
        Some(vec![Some((0, 2)), Some((0, 1))])
    );
    // Forward references find and number groups that start right after a name.
    assert_eq!(
        ascii(r"\k<b>(?<a>(?<b>x))", "x"),
        Some(vec![Some((0, 1)), Some((0, 1)), Some((0, 1))])
    );
    let pattern = r"(?<=\k<c>(?<a>(b))(?<c>x))y";
    assert_eq!(ascii(pattern, "xbxy").unwrap()[0], Some((3, 4)));
    assert_eq!(ascii(pattern, "bbxy"), None);
    // A lookbehind can set later groups first. A reference must also read
    // those groups if they have the same name.
    for groups in [String::new(), groups(1024)] {
        let pattern = format!(r"{groups}(?<x>a)|(?<=\k<x>(?<x>c))b");
        assert_eq!(ascii(&pattern, "cb"), None);
        assert_eq!(ascii(&pattern, "ccb").unwrap()[0], Some((2, 3)));
    }
    let re = compiled(br"(a)(?<x>b)|(?<$c2>c)(?<x>d)", F::INDICES);
    assert_eq!(re.capture_count, 5);
    assert_eq!(
        re.group_names,
        vec![
            None,
            None,
            Some("x".into()),
            Some("$c2".into()),
            Some("x".into())
        ]
    );
    assert_eq!(re.flags.0, F::INDICES | F::NAMED_GROUPS);
    assert_eq!(
        CompiledRegExp::from_bytecode(re.bytecode().to_vec(), &mut UnlimitedRegExpHost).unwrap(),
        re
    );
}

#[test]
fn flags_and_inline_modifiers() {
    let input = RegExpInput::Latin1(b"x\nAB\ncD");
    assert_eq!(
        captures(b"(?im:^ab$)(?s:.)c(?i:d)", 0, input, 0),
        Some(vec![Some((2, 7))])
    );
    assert_eq!(
        captures(b"(?i:a(?-i:b))", 0, RegExpInput::Latin1(b"ABAb"), 0),
        Some(vec![Some((2, 4))])
    );
    assert_eq!(
        captures(b"a.b", F::DOTALL, RegExpInput::Latin1(b"a\nb"), 0),
        Some(vec![Some((0, 3))])
    );
    assert_eq!(
        captures(b"a(?-s:.)b", F::DOTALL, RegExpInput::Latin1(b"a\nb"), 0),
        None
    );
    assert_eq!(
        captures(br"(a)\1", F::IGNORECASE, RegExpInput::Latin1(b"aA"), 0),
        Some(vec![Some((0, 2)), Some((0, 1))])
    );
    assert_eq!(
        captures(b"$", 0, RegExpInput::Latin1(b"a\n"), 0),
        Some(vec![Some((2, 2))])
    );
}

#[test]
fn sticky_and_start_index() {
    let input = RegExpInput::Latin1(b"xxaax");
    assert_eq!(captures(b"a+", F::GLOBAL | F::STICKY, input, 1), None);
    assert_eq!(
        captures(b"a+", F::GLOBAL | F::STICKY, input, 2),
        Some(vec![Some((2, 4))])
    );
    assert_eq!(
        captures(b"a+", F::GLOBAL, input, 1),
        Some(vec![Some((2, 4))])
    );
    assert_eq!(
        captures(b"a*", F::STICKY, input, 5),
        Some(vec![Some((5, 5))])
    );
    assert_eq!(captures(b"a*", F::STICKY, input, 6), None);
}

#[test]
fn utf16_indexing_and_surrogates() {
    let units = [0xd83d, 0xde00, 0xd800, 0x2028, b'z'.into()];
    let input = RegExpInput::Utf16(&units);
    assert_eq!(
        captures(b".", F::UNICODE | F::STICKY, input, 1),
        Some(vec![Some((0, 2))])
    );
    assert_eq!(
        captures(b".", F::STICKY, input, 1),
        Some(vec![Some((1, 2))])
    );
    assert_eq!(
        captures("😀".as_bytes(), F::UNICODE, input, 0),
        Some(vec![Some((0, 2))])
    );
    assert_eq!(
        captures(b"\xed\xa0\xbd\xed\xb8\x80", 0, input, 0),
        Some(vec![Some((0, 2))])
    );
    assert_eq!(
        captures(br"\uD83D\uDE00", F::UNICODE, input, 0),
        Some(vec![Some((0, 2))])
    );
    assert_eq!(
        captures(b"\xed\xa0\x80", F::UNICODE, input, 0),
        Some(vec![Some((2, 3))])
    );
    assert_eq!(
        captures(br"(?<=\u{1F600}).", F::UNICODE, input, 0),
        Some(vec![Some((2, 3))])
    );
    assert_eq!(
        captures(b"^z", F::MULTILINE, input, 0),
        Some(vec![Some((4, 5))])
    );
}

#[test]
fn escapes_and_predefined_classes() {
    assert_eq!(
        ascii(r"^\cA\123\8\08\x41\u0062\z$", "\u{1}S8\08Abz"),
        Some(vec![Some((0, 8))])
    );
    assert_eq!(ascii(r"^\c0$", r"\c0"), Some(vec![Some((0, 3))]));
    assert_eq!(ascii("a\0b", "a\0b"), Some(vec![Some((0, 3))]));
    assert_eq!(
        ascii(r"\b\w+\s\d+\S\b", "-ab 123c."),
        Some(vec![Some((1, 8))])
    );
    assert_eq!(
        captures(br"\s", 0, RegExpInput::Latin1(&[0xa0]), 0),
        Some(vec![Some((0, 1))])
    );
    assert_eq!(ascii(r"^(?:a){b}$", "a{b}"), Some(vec![Some((0, 4))]));
    assert_eq!(parse_escape(br"uD83D\uDE00x", 2), Ok((0x1f600, 11)));
    assert_eq!(parse_escape(br"uD83D\uDE00x", 1), Ok((0xd83d, 5)));
    assert_eq!(parse_escape(br"u{}", 2), Err(EscapeError::Malformed));
    assert_eq!(parse_escape(br"u{41}", 0), Err(EscapeError::Malformed));
    assert_eq!(parse_escape(br"u{41}", 1), Ok((65, 5)));
    assert_eq!(parse_escape(b"400", 0), Ok((32, 2)));
    assert_eq!(parse_escape(b"08", 2), Err(EscapeError::Malformed));
    assert_eq!(parse_escape(b"8", 2), Err(EscapeError::Unrecognized));
}

#[test]
fn unicode_sets_punctuators_are_reserved_only_inside_a_class() {
    for pattern in ["/", "-", "a&&b", "==", "[a&&b]"] {
        assert!(
            compile(
                pattern.as_bytes(),
                F(F::UNICODE_SETS),
                &mut UnlimitedRegExpHost
            )
            .is_ok(),
            "{pattern}"
        );
    }
    for pattern in ["[a&&]", "[&&]"] {
        assert!(
            matches!(
                compile(
                    pattern.as_bytes(),
                    F(F::UNICODE_SETS),
                    &mut UnlimitedRegExpHost
                ),
                Err(RegExpError::Syntax(_))
            ),
            "{pattern}"
        );
    }
}

#[test]
fn diagnostics() {
    for (pattern, flags, error) in [
        ("(?", 0, "invalid group"),
        ("(a", 0, "expecting ')'"),
        ("a)", 0, "extraneous characters at the end"),
        ("(?ii:a)", 0, "duplicate modifier: 'i'"),
        ("(?i-i:a)", 0, "invalid modifiers"),
        ("(?-:a)", 0, "invalid modifiers"),
        ("(?<x>a)(?<x>b)", 0, "duplicate group name"),
        ("(?<0>a)", 0, "invalid group name"),
        (r"\k<x>", F::UNICODE, "group name not defined"),
        (r"\k", F::UNICODE, "expecting group name"),
        (
            r"\x",
            F::UNICODE,
            "invalid escape sequence in regular expression",
        ),
        (
            r"\08",
            F::UNICODE,
            "invalid decimal escape in regular expression",
        ),
        (
            r"\2(a)",
            F::UNICODE,
            "back reference out of range in regular expression",
        ),
        ("a{3,2}", 0, "invalid repetition count"),
        ("a{1", F::UNICODE, "expecting '}'"),
        ("*", 0, "nothing to repeat"),
        ("[z-a]", 0, "invalid class range"),
        ("(?=a)?", F::UNICODE, "nothing to repeat"),
        ("\\", 0, "unexpected end"),
        (
            "[a==b]",
            F::UNICODE_SETS,
            "invalid class set operation in regular expression",
        ),
        (
            "[a-]",
            F::UNICODE_SETS,
            "invalid character in class in regular expression",
        ),
        (
            "[/]",
            F::UNICODE_SETS,
            "invalid character in class in regular expression",
        ),
        (r"\p", F::UNICODE, "expecting '{' after \\p"),
        (r"[\q]", F::UNICODE_SETS, "expecting '{' after \\q"),
    ] {
        let error = Err(RegExpError::Syntax(error.into()));
        assert_eq!(
            compile(pattern.as_bytes(), F(flags), &mut UnlimitedRegExpHost).map(|_| ()),
            error,
            "{pattern}"
        );
        assert_eq!(
            check(pattern.as_bytes(), F(flags), &mut UnlimitedRegExpHost),
            error,
            "{pattern}"
        );
    }
    // A check passes what only this engine's limits refuse.
    let repeats = format!("{}a{}", "(?:".repeat(256), "){2}".repeat(256));
    assert_eq!(
        compile(repeats.as_bytes(), F(0), &mut UnlimitedRegExpHost),
        Err(RegExpError::Syntax(
            "too many imbricated quantifiers".into()
        ))
    );
    assert_eq!(
        check(repeats.as_bytes(), F(0), &mut UnlimitedRegExpHost),
        Ok(())
    );
    let captures = "()".repeat(32_768);
    for result in [
        compile(captures.as_bytes(), F(0), &mut UnlimitedRegExpHost).map(|_| ()),
        check(captures.as_bytes(), F(0), &mut UnlimitedRegExpHost),
    ] {
        assert_eq!(result, Err(RegExpError::Syntax("too many captures".into())));
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// `count` empty groups, numbered from 1.
fn groups(count: usize) -> String {
    "()".repeat(count)
}

#[test]
fn byte_operands_keep_libregexps_bytecode() {
    // lre_compile of QuickJS-ng 0.17.0 with `y`, as the differential test
    // prints it.
    for (pattern, expected) in [
        (
            r"(?<a>\d{2,3}|b)\k<a>",
            "a000020130000000130013010f1c0000001b000300000024010030003900170001000000efffffff\
             0d030000000162001401200101140010610000",
        ),
        (
            r"(?:(a)|b(c))*\1\2",
            "200003013700000013000f270000002a001501020f0c000000130101610014010d0a000000016200\
             130201630014022b000dd4ffffff200101200102140010",
        ),
        (
            r"(?<=(a)\1)b",
            "200002001a0000001300280d00000022010114012c0161002c130111016200140010",
        ),
    ] {
        assert_eq!(
            hex(compiled(pattern.as_bytes(), F::STICKY).bytecode()),
            expected,
            "{pattern}"
        );
    }
    // The most groups whose numbers fit a byte take libregexp's 1,032 bytes.
    let re = compiled(format!("{}\\254", groups(254)).as_bytes(), F::STICKY);
    assert_eq!(re.capture_count, 255);
    assert_eq!(re.bytecode().len(), 1032);
    assert_eq!(
        hex(&re.bytecode()[..20]),
        "2000ff0000040000130013011401130214021303"
    );
}

#[test]
fn captures_go_up_to_v8s_limit() {
    let host = &mut UnlimitedRegExpHost;
    let pattern = groups(32_767);
    let re = compiled(pattern.as_bytes(), F::STICKY);
    assert_eq!(re.capture_count, 32_768);
    let bytecode = re.bytecode();
    // The count byte is 0 and the count follows the header.
    assert_eq!(bytecode[2], 0);
    assert_eq!(u16::from_ne_bytes([bytecode[8], bytecode[9]]), 32_768);
    assert_eq!(
        CompiledRegExp::from_bytecode(bytecode.to_vec(), host).unwrap(),
        re
    );
    let found = exec(&re, RegExpInput::Latin1(b""), 0, host)
        .unwrap()
        .unwrap();
    assert_eq!(found.captures, vec![Some((0, 0)); 32_768]);
    // Names are found without comparing each with every earlier one.
    let named: String = (0..32_767).map(|i| format!("(?<a{i}>)")).collect();
    let re = compiled(format!(r"\k<a32766>{named}\k<a0>").as_bytes(), F::STICKY);
    assert_eq!(re.group_names[32_767].as_deref(), Some("a32766"));
    assert!(
        exec(&re, RegExpInput::Latin1(b""), 0, host)
            .unwrap()
            .is_some()
    );
    assert_eq!(
        compile(format!("{named}(?<a5>)").as_bytes(), F(0), host),
        Err(RegExpError::Syntax("duplicate group name".into()))
    );
    // One name for every group, each in its own alternative.
    let pattern = format!(r"(?:{}(?<x>b))\k<x>", "(?<x>a)|".repeat(32_766));
    let re = compiled(pattern.as_bytes(), F::STICKY);
    let found = exec(&re, RegExpInput::Latin1(b"bb"), 0, host)
        .unwrap()
        .unwrap();
    assert_eq!(found.captures[32_767], Some((0, 1)));
    // One past a byte takes the wide header too.
    let re = compiled(groups(255).as_bytes(), F::STICKY);
    assert_eq!((re.capture_count, re.bytecode()[2]), (256, 0));
    assert_eq!(
        u16::from_ne_bytes([re.bytecode()[8], re.bytecode()[9]]),
        256
    );
}

#[test]
fn captures_past_254_save_reset_and_refer_back() {
    // Numbered and named references, backward and forward.
    let pattern = format!(r"^{}(?<n>a)\k<n>\300$", groups(299));
    let mut expected = vec![Some((0, 0)); 300];
    expected[0] = Some((0, 3));
    expected.push(Some((0, 1)));
    assert_eq!(ascii(&pattern, "aaa"), Some(expected.clone()));
    assert_eq!(ascii(&pattern, "aab"), None);
    let mut forward = expected;
    forward[0] = Some((0, 1));
    assert_eq!(
        ascii(&format!(r"^\k<n>\300{}(?<n>a)$", groups(299)), "a"),
        Some(forward)
    );
    let pattern = format!(r"^{}(a)\300$", groups(299));
    assert!(
        captures(
            pattern.as_bytes(),
            F::IGNORECASE,
            RegExpInput::Latin1(b"aA"),
            0
        )
        .is_some()
    );
    assert_eq!(ascii(&pattern, "aA"), None);
    // Backward references in a lookbehind read right to left.
    let pattern = format!(r"^{}(.)(.)(?<=\300\299)$", groups(298));
    assert!(ascii(&pattern, "aa").is_some());
    assert_eq!(ascii(&pattern, "ab"), None);
    // A name in two alternatives refers to whichever is set.
    let pattern = format!(r"^{}(?:(?<n>a)|(?<n>b))\k<n>$", groups(300));
    assert!(ascii(&pattern, "aa").is_some());
    assert!(ascii(&pattern, "bb").is_some());
    assert_eq!(ascii(&pattern, "ab"), None);
    // Each repetition clears the captures inside it, up to capture 261.
    let pattern = format!(r"^(?:{}(a)|b)+$", groups(260));
    let found = ascii(&pattern, "ab").unwrap();
    assert_eq!(found.len(), 262);
    assert!(found[1..].iter().all(Option::is_none));
    let found = ascii(&pattern, "ba").unwrap();
    assert_eq!(found[1], Some((1, 1)));
    assert_eq!(found[261], Some((1, 2)));
}

#[test]
fn long_capture_resets_and_reference_lists_poll_the_host() {
    // Each operation takes one instruction. The first resets 65,534 slots
    // and the second references 32,767 unset groups.
    let reset = format!("(?:{}){{0}}", groups(32_767));
    let refs = format!(r"(?:{}(?<x>b)){{0}}\k<x>", "(?<x>a)|".repeat(32_766));
    for pattern in [reset, refs] {
        let re = compiled(pattern.as_bytes(), F::STICKY);
        let input = RegExpInput::Latin1(b"");
        let mut host = Host::default();
        assert!(exec(&re, input, 0, &mut host).unwrap().is_some());
        assert!(host.polls >= 100, "{} polls", host.polls);
        let mut host = Host {
            interrupt: true,
            ..Default::default()
        };
        assert_eq!(
            exec(&re, input, 0, &mut host),
            Err(RegExpError::Interrupted)
        );
        assert_eq!((host.polls, host.bytes), (1, 0));
    }
}

#[test]
fn compiling_and_loading_poll_the_host() {
    // Each step of these grows with the pattern.
    let wide = format!(r"\k<x>{}(?<x>a)", groups(1024));
    let classes = "[a-z]".repeat(4096);
    let alternatives = "a|".repeat(4096);
    for pattern in [wide.as_str(), &classes, &alternatives] {
        let mut host = Host {
            interrupt: true,
            ..Default::default()
        };
        assert_eq!(
            compile(pattern.as_bytes(), F(0), &mut host),
            Err(RegExpError::Interrupted),
            "{}",
            &pattern[..20]
        );
        assert_eq!(host.polls, 1);
        assert_eq!(host.bytes, 0);
        let bytecode = compiled(pattern.as_bytes(), 0).bytecode().to_vec();
        let mut host = Host {
            interrupt: true,
            ..Default::default()
        };
        assert_eq!(
            CompiledRegExp::from_bytecode(bytecode, &mut host),
            Err(RegExpError::Interrupted)
        );
        assert_eq!(host.polls, 1);
        assert_eq!(host.bytes, 0);
    }
    // References to many groups count a step for each.
    let refs = format!(
        "(?:{}(?<x>b)){}",
        "(?<x>a)|".repeat(4095),
        r"\k<x>".repeat(500)
    );
    let mut host = Host::default();
    let bytecode = compile(refs.as_bytes(), F(0), &mut host)
        .unwrap()
        .bytecode()
        .to_vec();
    assert!(host.polls > 2000, "{} polls", host.polls);
    let mut host = Host::default();
    CompiledRegExp::from_bytecode(bytecode, &mut host).unwrap();
    assert!(host.polls > 2000, "{} polls", host.polls);
    let mut host = Host {
        interrupt: true,
        ..Default::default()
    };
    compile(b"(a|b)+c", F(0), &mut host).unwrap();
    assert_eq!(host.polls, 0);
}

#[test]
fn rejects_malformed_wide_bytecode() {
    let re = compiled(
        format!(r"{}(?<n>a)\k<n>", groups(300)).as_bytes(),
        F::STICKY,
    );
    let bytecode = re.bytecode();
    for truncated in 0..bytecode.len() {
        assert_eq!(
            check_bytecode(&bytecode[..truncated]),
            Err(RegExpError::InvalidBytecode),
            "{truncated}"
        );
    }
    let damage = |at: usize, bytes: &[u8]| {
        let mut damaged = bytecode.to_vec();
        damaged[at..at + bytes.len()].copy_from_slice(bytes);
        check_bytecode(&damaged)
    };
    // A count a byte holds, and one past V8's limit.
    assert_eq!(
        damage(8, &255u16.to_ne_bytes()),
        Err(RegExpError::InvalidBytecode)
    );
    assert_eq!(
        damage(8, &32_769u16.to_ne_bytes()),
        Err(RegExpError::InvalidBytecode)
    );
    // The body ends `BackRef16 1 301`, `SaveEnd 0`, `Match`.
    let body_len = u32::from_ne_bytes(bytecode[4..8].try_into().unwrap()) as usize;
    let back = 10 + body_len - 3 - 5;
    let [lo, hi] = 301u16.to_ne_bytes();
    let [one_lo, one_hi] = 1u16.to_ne_bytes();
    assert_eq!(bytecode[back + 1..back + 5], [one_lo, one_hi, lo, hi]);
    assert_eq!(
        damage(back + 3, &302u16.to_ne_bytes()),
        Err(RegExpError::InvalidBytecode)
    );
    assert_eq!(
        damage(back + 1, &0u16.to_ne_bytes()),
        Err(RegExpError::InvalidBytecode)
    );
    assert_eq!(damage(back + 3, &301u16.to_ne_bytes()), Ok(()));
}

#[derive(Default)]
struct Host {
    interrupt: bool,
    polls: usize,
    calls: usize,
    fail_at: Option<usize>,
    bytes: usize,
    peak: usize,
    limit: Option<usize>,
    stack_limit: Option<usize>,
}

impl RegExpHost for Host {
    fn poll_interrupt(&mut self) -> bool {
        self.polls += 1;
        self.interrupt
    }

    fn charge(&mut self, bytes: usize) -> Result<(), RegExpError> {
        self.calls += 1;
        if self.fail_at == Some(self.calls)
            || self.limit.is_some_and(|limit| self.bytes + bytes > limit)
        {
            return Err(RegExpError::OutOfMemory);
        }
        self.bytes += bytes;
        self.peak = self.peak.max(self.bytes);
        Ok(())
    }

    fn release(&mut self, bytes: usize) {
        self.bytes -= bytes;
    }

    fn check_stack(&mut self, bytes: usize) -> bool {
        self.stack_limit.is_none_or(|limit| bytes <= limit)
    }
}

#[test]
fn interrupts_and_stack_limit() {
    let subject = format!("{}b", "a".repeat(40));
    let input = RegExpInput::Latin1(subject.as_bytes());
    let re = compiled(b"^(a+)+$", F::STICKY);
    let mut host = Host {
        interrupt: true,
        ..Default::default()
    };
    assert_eq!(
        exec(&re, input, 0, &mut host),
        Err(RegExpError::Interrupted)
    );
    assert_eq!(host.polls, 1);
    assert_eq!(host.bytes, 0);
    let mut host = Host {
        stack_limit: Some(256),
        ..Default::default()
    };
    assert_eq!(
        exec(&re, input, 0, &mut host),
        Err(RegExpError::StackOverflow)
    );
    assert_eq!(host.bytes, 0);
    let nested = format!("{}a{}", "(?:".repeat(2048), ")".repeat(2048));
    assert_eq!(
        compile(nested.as_bytes(), F(0), &mut host),
        Err(RegExpError::StackOverflow)
    );
    assert_eq!(host.bytes, 0);
    assert_eq!(ascii(&nested, "a"), Some(vec![Some((0, 1))]));
    let look = format!("{}a{}a", "(?=".repeat(2048), ")".repeat(2048));
    assert_eq!(ascii(&look, "a"), Some(vec![Some((0, 1))]));
    let re = compiled(b"^(?:){2147483647}$", 0);
    let mut host = Host {
        interrupt: true,
        ..Default::default()
    };
    assert_eq!(
        exec(&re, RegExpInput::Latin1(b""), 0, &mut host),
        Err(RegExpError::Interrupted)
    );
    assert_eq!(host.polls, 1);
}

#[test]
fn long_character_repeats_use_bounded_backtracking_space() {
    let units: Vec<_> = "α😀".repeat(550_000).encode_utf16().collect();
    let input = RegExpInput::Utf16(&units);
    let mut host = Host {
        stack_limit: Some(256),
        limit: Some(1024),
        ..Default::default()
    };
    for (pattern, expected) in [
        (
            br"^\P{ASCII}+$".as_slice(),
            Some(vec![Some((0, units.len()))]),
        ),
        (
            br"^([^\d]*)\u{1F600}$",
            Some(vec![Some((0, units.len())), Some((0, units.len() - 2))]),
        ),
        (br"^\S+a$", None),
    ] {
        let re = compiled(pattern, F::UNICODE);
        assert_eq!(
            exec(&re, input, 0, &mut host).map(|m| m.map(|m| m.captures)),
            Ok(expected),
            "{pattern:?}"
        );
        assert_eq!(host.bytes, 0);
    }
    host.interrupt = true;
    let re = compiled(br"^\P{ASCII}+$", F::UNICODE);
    assert_eq!(
        exec(&re, input, 0, &mut host),
        Err(RegExpError::Interrupted)
    );
    assert_eq!(host.bytes, 0);
}

#[test]
fn long_character_repeats_with_assertions_use_bounded_backtracking_space() {
    let word = format!("{}b", "a".repeat(30_000));
    let lines = format!("{}b", "\n".repeat(30_000));
    let pairs: Vec<_> = format!("{}b", "😀".repeat(30_000)).encode_utf16().collect();
    for (pattern, flags, input, expected) in [
        (
            br"(?:\Ba)*b".as_slice(),
            0,
            RegExpInput::Latin1(word.as_bytes()),
            (1, word.len()),
        ),
        (
            br"(?:\Ba)+b",
            0,
            RegExpInput::Latin1(word.as_bytes()),
            (1, word.len()),
        ),
        (
            br"(?:a\B)*b",
            0,
            RegExpInput::Latin1(word.as_bytes()),
            (0, word.len()),
        ),
        (
            br"(?:^\n)*b",
            F::MULTILINE,
            RegExpInput::Latin1(lines.as_bytes()),
            (0, lines.len()),
        ),
        (
            br"^(?:\B\u{1f600})*\u{1f600}b$",
            F::UNICODE,
            RegExpInput::Utf16(&pairs),
            (0, pairs.len()),
        ),
    ] {
        let mut host = Host {
            stack_limit: Some(1024),
            limit: Some(1024),
            ..Default::default()
        };
        assert_eq!(
            exec(&compiled(pattern, flags), input, 0, &mut host).map(|m| m.map(|m| m.captures)),
            Ok(Some(vec![Some(expected)])),
            "{pattern:?}"
        );
        assert_eq!(host.bytes, 0);
    }
}

#[test]
fn start_loops_and_scans_poll_the_host() {
    // Each pattern runs for a long time without backtracking. They exercise
    // a first-character scan, a run of one character, a lazy run, a loop
    // over starting positions, and a scan for a string required in every
    // match.
    let subject = "a".repeat(100_000);
    let input = RegExpInput::Latin1(subject.as_bytes());
    for pattern in [
        br"z(a?)".as_slice(),
        br"^a+$",
        br"^a+?$",
        br"(?:a|b)c",
        br"\bz",
        br"(?:a|b)?zq",
    ] {
        let re = compiled(pattern, 0);
        let mut host = Host {
            interrupt: true,
            ..Default::default()
        };
        assert_eq!(
            exec(&re, input, 0, &mut host),
            Err(RegExpError::Interrupted),
            "{pattern:?}"
        );
        assert_eq!(host.polls, 1, "{pattern:?}");
        assert_eq!(host.bytes, 0, "{pattern:?}");
    }
}

#[test]
fn bounded_searches_stop_scanning_for_start_positions_at_the_limit() {
    let subject = "a".repeat(100_000);
    let wide: Vec<_> = subject.encode_utf16().collect();
    let latin1 = RegExpInput::Latin1(subject.as_bytes());
    let utf16 = RegExpInput::Utf16(&wide);
    for (pattern, input) in [
        ("z", latin1),
        ("z", utf16),
        ("α", utf16),
        ("z(a?)", latin1),
        ("(?:a|b)?zq", latin1),
        ("b+zq", latin1),
    ] {
        let re = compiled(pattern.as_bytes(), 0);
        let mut host = Host {
            interrupt: true,
            ..Default::default()
        };
        assert_eq!(
            exec_spans_within(&re, input, 0, 10, &mut host),
            Ok(None),
            "{pattern}"
        );
        assert_eq!(
            exec_single_within(&re, input, 0, 10, &mut host),
            Ok(None),
            "{pattern}"
        );
        assert_eq!(host.polls, 0, "{pattern}");
    }
}

#[test]
fn bounded_searches_may_match_past_the_last_start() {
    for (pattern, subject, last, expected) in [
        ("zq", "aazq", 2, Some((2, 4))),
        ("z(q)", "aazq", 2, Some((2, 4))),
        ("(?:a|b)?zq", "wwaazq", 3, Some((3, 6))),
        ("(?:a|b)?zq", "wwaazq", 2, None),
        ("a+zq", "wwaaaazq", 2, Some((2, 8))),
        ("a$|$", "a", 0, Some((0, 1))),
        ("z|$", "a", 0, None),
        ("z|$", "a", 1, Some((1, 1))),
    ] {
        let re = compiled(pattern.as_bytes(), 0);
        let input = RegExpInput::Latin1(subject.as_bytes());
        assert_eq!(
            exec_single_within(&re, input, 0, last, &mut UnlimitedRegExpHost),
            Ok(expected),
            "{pattern}"
        );
        assert_eq!(
            exec_spans_within(&re, input, 0, last, &mut UnlimitedRegExpHost)
                .map(|m| m.and_then(|spans| spans.as_slice()[0])),
            Ok(expected),
            "{pattern}"
        );
    }
}

#[test]
fn borrowed_spans_avoid_allocating_an_owned_match() {
    let pattern = "()".repeat(17) + "(z)?";
    let re = compiled(pattern.as_bytes(), 0);
    let input = RegExpInput::Latin1(b"a");
    let mut host = Host::default();
    let spans = visit_spans_within(&re, input, 0, 0, &mut host, |spans| {
        (spans.len(), spans.get(0), spans.get(9), spans.get(18))
    });
    assert_eq!(spans, Ok(Some((19, Some((0, 0)), Some((0, 0)), None))));
    assert_eq!(host.bytes, 0);
    host.limit = Some(host.peak);
    assert_eq!(
        exec_spans_within(&re, input, 0, 0, &mut host),
        Err(RegExpError::OutOfMemory)
    );
    assert_eq!(
        visit_spans_within(&re, input, 0, 0, &mut host, |spans| spans.get(0)),
        Ok(Some(Some((0, 0))))
    );

    let literal = compiled(b"z", 0);
    assert_eq!(
        visit_spans_within(
            &literal,
            RegExpInput::Latin1(b"azz"),
            0,
            1,
            &mut host,
            |spans| (spans.len(), spans.get(0))
        ),
        Ok(Some((1, Some((1, 2)))))
    );
    assert_eq!(
        visit_spans_within(
            &literal,
            RegExpInput::Latin1(b"azz"),
            0,
            0,
            &mut host,
            |_| panic!("matched outside the search range")
        ),
        Ok(None::<()>)
    );
}

#[test]
fn split_runs_rewind_at_code_point_boundaries() {
    let input = RegExpInput::Utf16(&[0xdc00, 0x3b1, 0xd83d, 0xde00, 0xd800, 0x3b2, 0xde00]);
    for flags in [F::UNICODE, F::UNICODE_SETS] {
        assert_eq!(
            captures(
                br"^(\P{ASCII}+)(\u{1f600}\uD800\u03B2\uDE00)$",
                flags,
                input,
                0
            ),
            Some(vec![Some((0, 7)), Some((0, 2)), Some((2, 7))]),
        );
    }
    assert_eq!(
        captures(br"^(.+)(\uDE00\uD800\u03B2\uDE00)$", 0, input, 0),
        Some(vec![Some((0, 7)), Some((0, 3)), Some((3, 7))]),
    );
}

#[test]
fn allocation_failures_release_charges() {
    let pattern = br"(?<start>(?:(a|b){2,14}?)+)(?<end>a*)c";
    let mut host = Host::default();
    let re = compile(pattern, F(0), &mut host).unwrap();
    assert_eq!(host.bytes, 0);
    for fail_at in 1..=host.calls {
        let mut host = Host {
            fail_at: Some(fail_at),
            ..Default::default()
        };
        assert_eq!(
            compile(pattern, F(0), &mut host),
            Err(RegExpError::OutOfMemory),
            "allocation {fail_at}"
        );
        assert_eq!(host.bytes, 0);
    }
    let input = RegExpInput::Latin1(b"aaaaaaaaaaaaaaaaaaaaaaaaaaaac");
    let mut host = Host::default();
    assert!(exec(&re, input, 0, &mut host).unwrap().is_some());
    assert_eq!(host.bytes, 0);
    for fail_at in 1..=host.calls {
        let mut host = Host {
            fail_at: Some(fail_at),
            ..Default::default()
        };
        assert_eq!(
            exec(&re, input, 0, &mut host),
            Err(RegExpError::OutOfMemory),
            "allocation {fail_at}"
        );
        assert_eq!(host.bytes, 0);
    }
    let mut host = Host {
        limit: Some(host.peak - 1),
        ..Default::default()
    };
    assert_eq!(
        exec(&re, input, 0, &mut host),
        Err(RegExpError::OutOfMemory)
    );
}

#[test]
fn character_sets_respect_allocation_limits() {
    let patterns = [
        br"[[a-z]--[aeiou]]".as_slice(),
        br"[\q{ab|a|xy|}]",
        br"\p{RGI_Emoji}",
    ];
    for pattern in patterns {
        let mut host = Host::default();
        let _ = compile(pattern, F(F::UNICODE_SETS), &mut host).unwrap();
        assert_eq!(host.bytes, 0);
        for fail_at in [1, host.calls / 2, host.calls] {
            let mut host = Host {
                fail_at: Some(fail_at),
                ..Default::default()
            };
            assert_eq!(
                compile(pattern, F(F::UNICODE_SETS), &mut host),
                Err(RegExpError::OutOfMemory)
            );
            assert_eq!(host.bytes, 0);
        }
    }
}

#[test]
fn rejects_malformed_bytecode() {
    let re = compiled(br"(?<a>\d{2,3}|b)\k<a>", F::STICKY);
    let bytecode = re.bytecode();
    for truncated in 0..bytecode.len() {
        assert_eq!(
            check_bytecode(&bytecode[..truncated]),
            Err(RegExpError::InvalidBytecode)
        );
        assert_eq!(
            CompiledRegExp::from_bytecode(bytecode[..truncated].to_vec(), &mut UnlimitedRegExpHost),
            Err(RegExpError::InvalidBytecode)
        );
    }
    for (pos, byte) in [
        (2, 0),
        (3, 0),
        (4, 255),
        (8, 0xff),
        (9, 100),
        (11, 255),
        (13, 1),
        (bytecode.len() - 3, 0xff),
    ] {
        let mut damaged = bytecode.to_vec();
        damaged[pos] = byte;
        assert_eq!(
            check_bytecode(&damaged),
            Err(RegExpError::InvalidBytecode),
            "byte {pos}"
        );
        assert_eq!(
            CompiledRegExp::from_bytecode(damaged, &mut UnlimitedRegExpHost),
            Err(RegExpError::InvalidBytecode),
            "byte {pos}"
        );
    }
    let mut damaged = compiled(b"(?=a)a", F::STICKY).bytecode().to_vec();
    damaged[10] = 17;
    assert_eq!(
        CompiledRegExp::from_bytecode(damaged.clone(), &mut UnlimitedRegExpHost),
        Err(RegExpError::InvalidBytecode)
    );
    // Replace `Look` with `LookMatch` and four `Any` instructions. The
    // unmatched end of a lookahead passes structural checks but fails when
    // `exec` reaches it.
    damaged[11..15].fill(6);
    check_bytecode(&damaged).unwrap();
    let damaged = CompiledRegExp::from_bytecode(damaged, &mut UnlimitedRegExpHost).unwrap();
    assert_eq!(
        exec(
            &damaged,
            RegExpInput::Latin1(b"a"),
            0,
            &mut UnlimitedRegExpHost
        ),
        Err(RegExpError::InvalidBytecode)
    );
}

#[test]
fn unicode_classes_properties_and_case_folding() {
    assert_eq!(ascii(r"^[a-z][\w-][\D]$", "a-b"), Some(vec![Some((0, 3))]));
    assert_eq!(ascii(r"[\s-0]", "-"), Some(vec![Some((0, 1))]));
    let input: Vec<_> = "αΩ ſK K β".encode_utf16().collect();
    let input = RegExpInput::Utf16(&input);
    assert_eq!(
        captures(br"\p{Script=Greek}+", F::UNICODE, input, 0),
        Some(vec![Some((0, 2))])
    );
    assert_eq!(
        captures(br"\p{scx=Grek}+", F::UNICODE, input, 0),
        Some(vec![Some((0, 2))])
    );
    assert_eq!(
        captures(br"\p{gc=Uppercase_Letter}", F::UNICODE, input, 0),
        Some(vec![Some((1, 2))])
    );
    assert_eq!(
        captures(br"\b[A-Z]+\b", F::UNICODE | F::IGNORECASE, input, 0),
        Some(vec![Some((3, 5))])
    );
    assert_eq!(
        captures(br"\b[A-Z]+\b", F::IGNORECASE, input, 0),
        Some(vec![Some((4, 5))])
    );
    assert_eq!(
        captures(
            "(?<β>\\P{ASCII})\\k<β>".as_bytes(),
            F::UNICODE,
            RegExpInput::Utf16(&[0x3b2, 0x3b2]),
            0
        ),
        Some(vec![Some((0, 2)), Some((0, 1))])
    );
    assert_eq!(
        captures(br"\s", 0, RegExpInput::Utf16(&[0xfeff]), 0),
        Some(vec![Some((0, 1))])
    );
    assert_eq!(
        captures(
            br"[^a]",
            F::UNICODE,
            RegExpInput::Utf16(&[0xd83d, 0xde00]),
            0
        ),
        Some(vec![Some((0, 2))])
    );
}

#[test]
fn unicode_set_operations_and_strings() {
    let v = F::UNICODE_SETS;
    let input = RegExpInput::Latin1(b"aabb");
    assert_eq!(
        captures(br"[[a-z]--[b-z]]+", v, input, 0),
        Some(vec![Some((0, 2))])
    );
    assert_eq!(
        captures(br"[[a-z]&&[b-z]]+", v, input, 0),
        Some(vec![Some((2, 4))])
    );
    assert_eq!(
        captures(br"[\q{a|aa|aab|}]b", v, input, 0),
        Some(vec![Some((0, 4))])
    );
    assert_eq!(
        captures(br"[\q{aab|aa|a}--\q{aab|aa}]", v, input, 0),
        Some(vec![Some((0, 1))])
    );
    assert_eq!(
        captures(br"[\q{aa|bb}&&\q{bb|cc}]", v, input, 0),
        Some(vec![Some((2, 4))])
    );
    assert_eq!(
        captures(br"[\q{AA|aab}]", v | F::IGNORECASE, input, 0),
        Some(vec![Some((0, 3))])
    );
    let input: Vec<_> = "x🇪🇺🤦‍♀️y".encode_utf16().collect();
    assert_eq!(
        captures(
            br"\p{RGI_Emoji}+$",
            v,
            RegExpInput::Utf16(&input[..input.len() - 1]),
            0
        ),
        Some(vec![Some((1, input.len() - 1))])
    );
}

#[test]
fn set_operations_and_moved_code_poll_the_host_by_their_work() {
    // These short patterns require a lot of work. Each RGI_Emoji operand
    // contains about 3,700 strings. A class of distinct characters copies
    // its ranges for each character. Each alternative or term in a
    // lookbehind moves all preceding code.
    let distinct: String = (0..4000u32)
        .map(|i| char::from_u32(0x4e00 + 2 * i).unwrap())
        .collect();
    let cases = [
        (
            r"[\p{RGI_Emoji}--\p{RGI_Emoji}]".repeat(10),
            F::UNICODE_SETS,
            1000,
        ),
        (r"[\p{L}]".repeat(50), F::UNICODE | F::IGNORECASE, 100),
        (format!("[{distinct}]"), 0, 1000),
        ("a|".repeat(4000), 0, 500),
        (format!("(?<={})", "a".repeat(4000)), 0, 300),
    ];
    for (pattern, flags, expected) in cases {
        let mut host = Host::default();
        compile(pattern.as_bytes(), F(flags), &mut host).unwrap();
        let start: String = pattern.chars().take(12).collect();
        assert!(host.polls >= expected, "{start}: {} polls", host.polls);
    }
}

#[test]
fn negated_classes_refuse_what_may_contain_strings() {
    // Whether a class may contain strings follows from its syntax, as the
    // specification's MayContainStrings says, even where the set it builds
    // holds none.
    for (pattern, valid) in [
        (r"[^\p{RGI_Emoji}]", false),
        (r"[^\q{ab}]", false),
        (r"[^\q{}]", false),
        (r"[^\q{a|}]", false),
        (r"[^\q{a|b}]", true),
        (r"[^[\p{RGI_Emoji}--\p{RGI_Emoji}]]", false),
        (r"[^\q{ab}--\q{ab}]", false),
        (r"[^\p{RGI_Emoji}--a]", false),
        (r"[^a--\p{RGI_Emoji}]", true),
        (r"[^\p{RGI_Emoji}&&a]", true),
        (r"[^a&&\q{ab}]", true),
        (r"[^[\p{RGI_Emoji}&&\q{ab}]]", false),
        (r"[^[a\q{ab}]--[a]]", false),
        (r"[^[^a]]", true),
        (r"[^\p{L}\q{a|b}]", true),
        (r"[^\P{RGI_Emoji}]", false),
        (r"[[^\q{ab}]]", false),
        (r"[[\p{RGI_Emoji}]&&[a]]", true),
        (r"[^[[\p{RGI_Emoji}]&&[a]]]", true),
    ] {
        let flags = F(F::UNICODE_SETS);
        let compiled = compile(pattern.as_bytes(), flags, &mut UnlimitedRegExpHost);
        assert_eq!(compiled.is_ok(), valid, "{pattern}");
        let checked = check(pattern.as_bytes(), flags, &mut UnlimitedRegExpHost);
        assert_eq!(checked, compiled.map(|_| ()), "{pattern}");
    }
}

#[test]
fn a_check_refuses_what_compiling_refuses_on_random_patterns() {
    const TOKENS: &[&str] = &[
        "a",
        "b",
        "-",
        "^",
        "$",
        ".",
        "|",
        "(",
        ")",
        "(?:",
        "(?<x>",
        "(?<y>",
        "(?=",
        "(?!",
        "(?<=",
        "(?<!",
        "(?i:",
        "(?-i:",
        "(?im-s:",
        "[",
        "]",
        "[^",
        "--",
        "&&",
        "*",
        "+",
        "?",
        "*?",
        "{2}",
        "{2,}",
        "{1,3}",
        "{3,1}",
        "{",
        "}",
        r"\",
        r"\1",
        r"\2",
        r"\k<x>",
        r"\k<z>",
        r"\k",
        r"\d",
        r"\D",
        r"\s",
        r"\w",
        r"\b",
        r"\B",
        r"\u{1F600}",
        r"A",
        r"\ud83d",
        r"\x41",
        r"\cA",
        r"\c",
        r"\0",
        r"\00",
        r"\-",
        r"\q{ab|c|}",
        r"\q{a}",
        r"\q{",
        r"\p{L}",
        r"\p{Lu}",
        r"\P{Ll}",
        r"\p{Script=Greek}",
        r"\p{sc=Nope}",
        r"\p{gc=Lu}",
        r"\p{ASCII}",
        r"\p{Nope}",
        r"\p{Basic_Emoji}",
        r"\P{Basic_Emoji}",
        r"\p{Emoji_Keycap_Sequence}",
        r"\p",
        "\u{e9}",
        "\u{1F600}",
        "/",
        "=",
        "!",
        "&",
        "#",
    ];
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let all_flags = [
        0,
        F::UNICODE,
        F::UNICODE_SETS,
        F::IGNORECASE,
        F::UNICODE | F::IGNORECASE,
        F::UNICODE_SETS | F::IGNORECASE,
        F::MULTILINE | F::DOTALL,
    ];
    let (mut valid, mut invalid) = (0, 0);
    for _ in 0..60_000 {
        let len = 1 + rng.below(10) as usize;
        let pattern: String = (0..len)
            .map(|_| TOKENS[rng.below(TOKENS.len() as u64) as usize])
            .collect();
        let flags = F(all_flags[rng.below(all_flags.len() as u64) as usize]);
        let compiled = compile(pattern.as_bytes(), flags, &mut UnlimitedRegExpHost);
        let checked = check(pattern.as_bytes(), flags, &mut UnlimitedRegExpHost);
        assert_eq!(
            checked,
            compiled.map(|_| ()),
            "{pattern} with flags {}",
            flags.0
        );
        if checked.is_ok() {
            valid += 1;
        } else {
            invalid += 1;
        }
    }
    assert!(
        valid > 5_000 && invalid > 5_000,
        "{valid} valid, {invalid} invalid"
    );
}

#[test]
fn a_check_works_in_proportion_to_the_pattern() {
    // Compiling these patterns takes disproportionate time. A check reads
    // each token once, so it polls at most once per 1024 tokens.
    let distinct: String = (0..4000u32)
        .map(|i| char::from_u32(0x4e00 + 2 * i).unwrap())
        .collect();
    for (pattern, flags) in [
        (
            r"[\p{RGI_Emoji}--\p{RGI_Emoji}]".repeat(100),
            F::UNICODE_SETS,
        ),
        (r"[\p{L}]".repeat(500), F::UNICODE | F::IGNORECASE),
        (format!("[{distinct}]"), 0),
        ("a|".repeat(4000), 0),
        (format!("(?<={})", "a".repeat(4000)), 0),
        (
            format!(
                r"(?:{}(?<x>b)){}",
                "(?<x>a)|".repeat(4000),
                r"\k<x>".repeat(4000)
            ),
            0,
        ),
    ] {
        let mut host = Host::default();
        check(pattern.as_bytes(), F(flags), &mut host).unwrap();
        let start: String = pattern.chars().take(12).collect();
        assert!(
            host.polls <= pattern.len() / 1024 + 1,
            "{start}: {} polls",
            host.polls
        );
        assert!(
            host.peak <= 4 * pattern.len() + 4096,
            "{start}: {} bytes",
            host.peak
        );
        assert_eq!(host.bytes, 0);
    }
}

#[test]
fn literal_searches_poll_by_the_units_they_compare() {
    // Each start compares about 4,000 units of the literal before the final
    // `b` fails it, 16 million in all.
    let literal = format!("{}b", "a".repeat(4000));
    let subject = "a".repeat(8000);
    let input = RegExpInput::Latin1(subject.as_bytes());
    let short: Vec<String> = [
        literal.clone(),
        format!("x|{literal}"),
        format!("(?:{literal})+"),
    ]
    .into_iter()
    .filter_map(|pattern| {
        let re = compiled(pattern.as_bytes(), 0);
        let mut host = Host::default();
        assert_eq!(exec(&re, input, 0, &mut host), Ok(None));
        let start: String = pattern.chars().take(12).collect();
        (host.polls < 1000).then(|| format!("{start}: {} polls", host.polls))
    })
    .collect();
    assert!(short.is_empty(), "{short:?}");
}
