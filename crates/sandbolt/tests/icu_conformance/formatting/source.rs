// The resource reader follows Ekuma's 0BSD ICU fixture adapters.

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
