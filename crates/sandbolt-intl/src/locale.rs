use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Write};

use crate::{LocaleError, lookup, packed, tables};

pub(crate) type LanguageRule = (
    &'static str,
    &'static str,
    &'static str,
    &'static [&'static str],
    &'static str,
);

#[derive(Clone, Debug, Eq, PartialEq)]
struct LanguageId {
    language: String,
    script: Option<String>,
    region: Option<String>,
    variants: BTreeSet<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Locale {
    base: LanguageId,
    attributes: BTreeSet<String>,
    keywords: BTreeMap<String, String>,
    extensions: BTreeMap<char, String>,
    private: Option<String>,
}

fn alpha(s: &str) -> bool {
    s.bytes().all(|b| b.is_ascii_alphabetic())
}

fn digits(s: &str) -> bool {
    s.bytes().all(|b| b.is_ascii_digit())
}

fn alnum(s: &str) -> bool {
    s.bytes().all(|b| b.is_ascii_alphanumeric())
}

fn language(s: &str) -> bool {
    matches!(s.len(), 2 | 3 | 5..=8) && alpha(s)
}

fn script(s: &str) -> bool {
    s.len() == 4 && alpha(s)
}

fn region(s: &str) -> bool {
    s.len() == 2 && alpha(s) || s.len() == 3 && digits(s)
}

fn variant(s: &str) -> bool {
    (matches!(s.len(), 5..=8) || s.len() == 4 && s.as_bytes()[0].is_ascii_digit()) && alnum(s)
}

fn type_part(s: &str) -> bool {
    (3..=8).contains(&s.len()) && alnum(s)
}

fn title_case(s: &str) -> String {
    let mut s = s.to_ascii_lowercase();
    s[..1].make_ascii_uppercase();
    s
}

impl LanguageId {
    fn take(parts: &mut &[&str]) -> Result<Self, LocaleError> {
        let Some((&lang, tail)) = parts.split_first().filter(|(s, _)| language(s)) else {
            return Err(LocaleError);
        };
        *parts = tail;
        let mut take = |test: fn(&str) -> bool| {
            let (&value, tail) = parts.split_first().filter(|(s, _)| test(s))?;
            *parts = tail;
            Some(value)
        };
        let script = take(script).map(title_case);
        let region = take(region).map(str::to_ascii_uppercase);
        let mut variants = BTreeSet::new();
        while let Some(value) = take(variant) {
            if !variants.insert(value.to_ascii_lowercase()) {
                return Err(LocaleError);
            }
        }
        Ok(Self {
            language: lang.to_ascii_lowercase(),
            script,
            region,
            variants,
        })
    }

    fn parse(tag: &str) -> Result<Self, LocaleError> {
        let parts: Vec<_> = tag.split('-').collect();
        let mut rest = parts.as_slice();
        let base = Self::take(&mut rest)?;
        if !rest.is_empty() {
            return Err(LocaleError);
        }
        Ok(base)
    }

    fn canonicalize(&mut self) {
        loop {
            if let Some(&(lang, script, region, variants, replacement)) = tables::LANGUAGE_RULES
                .iter()
                .find(|&&(lang, script, region, variants, _)| {
                    (lang == self.language || lang == "und")
                        && (script.is_empty()
                            || self
                                .script
                                .as_deref()
                                .is_some_and(|s| s.eq_ignore_ascii_case(script)))
                        && (region.is_empty()
                            || self
                                .region
                                .as_deref()
                                .is_some_and(|r| r.eq_ignore_ascii_case(region)))
                        && variants.iter().all(|v| self.variants.contains(*v))
                })
            {
                self.replace_language_alias(
                    lang != "und",
                    !script.is_empty(),
                    !region.is_empty(),
                    variants,
                    replacement,
                );
                continue;
            }
            if let Some(replacement) = lookup(tables::LANGUAGE_ALIASES, &self.language) {
                self.replace_language_alias(true, false, false, &[], replacement);
                continue;
            }
            if let Some(script) = &mut self.script
                && let Some(replacement) =
                    lookup(tables::SCRIPT_ALIASES, &script.to_ascii_lowercase())
            {
                *script = title_case(replacement);
                continue;
            }
            if let Some(aliases) = self
                .region
                .as_ref()
                .and_then(|region| lookup(tables::TERRITORY_ALIASES, &region.to_ascii_lowercase()))
            {
                let replacement = if let Some((first, _)) = aliases.split_once(' ') {
                    let likely = Self {
                        region: None,
                        ..self.clone()
                    }
                    .maximal();
                    let preferred = likely.region.unwrap_or_default();
                    aliases
                        .split(' ')
                        .find(|r| r.eq_ignore_ascii_case(&preferred))
                        .unwrap_or(first)
                } else {
                    aliases
                };
                self.region = Some(replacement.to_ascii_uppercase());
                continue;
            }
            let replaced = self.variants.iter().find_map(|variant| {
                lookup(tables::LEGACY_VARIANT_ALIASES, variant)
                    .map(|replacement| (variant.clone(), replacement, true))
                    .or_else(|| {
                        lookup(tables::VARIANT_ALIASES, variant)
                            .map(|replacement| (variant.clone(), replacement, false))
                    })
            });
            let Some((variant, replacement, language_rule)) = replaced else {
                break;
            };
            if language_rule {
                self.replace_language_alias(false, false, false, &[&variant], replacement);
            } else {
                self.variants.remove(&variant);
                self.variants.insert(replacement.to_owned());
            }
        }
    }

    fn replace_language_alias(
        &mut self,
        language: bool,
        script: bool,
        region: bool,
        variants: &[&str],
        replacement: &str,
    ) {
        let next = Self::parse(replacement).expect("CLDR language alias");
        if language || self.language == "und" {
            self.language = next.language;
        }
        if script || self.script.is_none() {
            self.script = next.script;
        }
        if region || self.region.is_none() {
            self.region = next.region;
        }
        if !variants.is_empty() || self.variants.is_empty() {
            for variant in variants {
                self.variants.remove(*variant);
            }
            self.variants.extend(next.variants);
        }
    }

    fn maximal(&self) -> Self {
        let script = self.script.as_deref().filter(|s| *s != "Zzzz");
        let region = self.region.as_deref().filter(|s| *s != "ZZ");
        if self.language != "und" && script.is_some() && region.is_some() {
            return self.clone();
        }
        let match_likely = |lang: &str| {
            let mut key = String::from(lang);
            let bare = key.len();
            if let Some(script) = script {
                let _ = write!(key, "-{script}");
            }
            let with_script = key.len();
            if let Some(region) = region.filter(|_| script.is_some()) {
                let _ = write!(key, "-{region}");
                key.make_ascii_lowercase();
                if let Some(found) = packed::likely(&key) {
                    return Some(found);
                }
                key.truncate(with_script);
            }
            if script.is_some() {
                key.make_ascii_lowercase();
                if let Some(found) = packed::likely(&key) {
                    return Some(found);
                }
                key.truncate(bare);
            }
            if let Some(region) = region {
                let _ = write!(key, "-{region}");
                key.make_ascii_lowercase();
                if let Some(found) = packed::likely(&key) {
                    return Some(found);
                }
            }
            packed::likely(lang)
        };
        let likely = match_likely(&self.language);
        let Some(likely) = likely else {
            return self.clone();
        };
        let mut base = Self::parse(likely).expect("CLDR likely subtag");
        if self.language != "und" {
            base.language.clone_from(&self.language);
        }
        if let Some(script) = script {
            base.script = Some(script.into());
        }
        if let Some(region) = region {
            base.region = Some(region.into());
        }
        base.variants.clone_from(&self.variants);
        base
    }
}

impl fmt::Display for LanguageId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.language)?;
        if let Some(script) = &self.script {
            write!(f, "-{script}")?;
        }
        if let Some(region) = &self.region {
            write!(f, "-{region}")?;
        }
        for variant in &self.variants {
            write!(f, "-{variant}")?;
        }
        Ok(())
    }
}

impl Locale {
    #[cfg(feature = "intl-displaynames")]
    pub(crate) fn parse_base(tag: &str) -> Result<Self, LocaleError> {
        let mut base = LanguageId::parse(tag)?;
        base.canonicalize();
        Ok(Self {
            base,
            attributes: BTreeSet::new(),
            keywords: BTreeMap::new(),
            extensions: BTreeMap::new(),
            private: None,
        })
    }

    pub fn parse(tag: &str) -> Result<Self, LocaleError> {
        let lower = tag.to_ascii_lowercase();
        let parts: Vec<_> = lower.split('-').collect();
        let mut parts = parts.as_slice();
        let mut base = LanguageId::take(&mut parts)?;
        let mut attributes = BTreeSet::new();
        let mut keywords = BTreeMap::new();
        let mut extensions = BTreeMap::new();
        let mut private = None;
        while let Some((&singleton, rest)) = parts.split_first() {
            if singleton.len() != 1 || !alnum(singleton) {
                return Err(LocaleError);
            }
            let singleton = char::from(singleton.as_bytes()[0]);
            if singleton == 'x' {
                if rest.is_empty() || !rest.iter().all(|s| (1..=8).contains(&s.len()) && alnum(s)) {
                    return Err(LocaleError);
                }
                private = Some(rest.join("-"));
                break;
            }
            let end = rest.iter().position(|p| p.len() == 1).unwrap_or(rest.len());
            let (extension, tail) = rest.split_at(end);
            parts = tail;
            if extension.is_empty()
                || !extension
                    .iter()
                    .all(|s| (2..=8).contains(&s.len()) && alnum(s))
                || extensions.contains_key(&singleton)
            {
                return Err(LocaleError);
            }
            let text = match singleton {
                'u' => {
                    let end = extension
                        .iter()
                        .position(|s| s.len() == 2)
                        .unwrap_or(extension.len());
                    attributes.extend(extension[..end].iter().map(|s| (*s).to_owned()));
                    let mut fields = &extension[end..];
                    while let Some((&key, rest)) = fields.split_first() {
                        if !key.as_bytes()[1].is_ascii_alphabetic() {
                            return Err(LocaleError);
                        }
                        let end = rest.iter().position(|s| s.len() == 2).unwrap_or(rest.len());
                        keywords
                            .entry(key.to_owned())
                            .or_insert_with(|| canonical_type(key, &rest[..end].join("-"), true));
                        fields = &rest[end..];
                    }
                    String::new()
                }
                't' => transform(extension)?,
                _ => extension.join("-"),
            };
            extensions.insert(singleton, text);
        }
        extensions.remove(&'u');
        base.canonicalize();
        Ok(Self {
            base,
            attributes,
            keywords,
            extensions,
            private,
        })
    }

    pub fn language(&self) -> &str {
        &self.base.language
    }
    pub fn script(&self) -> Option<&str> {
        self.base.script.as_deref()
    }
    pub fn region(&self) -> Option<&str> {
        self.base.region.as_deref()
    }
    pub fn variants(&self) -> impl Iterator<Item = &str> + Clone {
        self.base.variants.iter().map(String::as_str)
    }
    pub fn base_name(&self) -> String {
        self.base.to_string()
    }

    pub fn set_language(&mut self, value: &str) -> Result<(), LocaleError> {
        if !language(value) {
            return Err(LocaleError);
        }
        self.base.language = value.to_ascii_lowercase();
        Ok(())
    }

    pub fn set_script(&mut self, value: &str) -> Result<(), LocaleError> {
        if !script(value) {
            return Err(LocaleError);
        }
        self.base.script = Some(title_case(value));
        Ok(())
    }

    pub fn set_region(&mut self, value: &str) -> Result<(), LocaleError> {
        if !region(value) {
            return Err(LocaleError);
        }
        self.base.region = Some(value.to_ascii_uppercase());
        Ok(())
    }

    pub fn set_variants(&mut self, value: &str) -> Result<(), LocaleError> {
        let mut variants = BTreeSet::new();
        for part in value.split('-') {
            if !variant(part) || !variants.insert(part.to_ascii_lowercase()) {
                return Err(LocaleError);
            }
        }
        self.base.variants = variants;
        Ok(())
    }

    pub fn canonicalize_base(&mut self) {
        self.base.canonicalize();
    }

    pub fn keyword(&self, key: &str) -> Option<&str> {
        self.keywords.get(key).map(String::as_str)
    }

    pub fn set_keyword(&mut self, key: &'static str, value: &str) -> Result<(), LocaleError> {
        if !value.split('-').all(type_part) {
            return Err(LocaleError);
        }
        self.keywords.insert(
            key.into(),
            canonical_type(key, &value.to_ascii_lowercase(), true),
        );
        Ok(())
    }

    pub fn maximize(&mut self) {
        self.base = self.base.maximal();
    }

    pub fn minimize(&mut self) {
        let maximal = self.base.maximal();
        let mut trial = LanguageId {
            script: None,
            region: None,
            ..maximal.clone()
        };
        if trial.maximal() != maximal {
            trial.region.clone_from(&maximal.region);
            if trial.maximal() != maximal {
                trial.region = None;
                trial.script.clone_from(&maximal.script);
                if trial.maximal() != maximal {
                    trial.region = maximal.region;
                }
            }
        }
        self.base = trial;
    }

    pub(crate) fn effective_region(&self, has_data: impl FnOnce(&str) -> bool) -> String {
        let override_region = self
            .keyword("rg")
            .and_then(|s| s.strip_suffix("zzzz"))
            .filter(|s| region(s) && has_data(s));
        let subdivision = self.keyword("sd").and_then(subdivision_region);
        override_region
            .or(self.region())
            .or(subdivision)
            .map(str::to_ascii_lowercase)
            .or_else(|| self.base.maximal().region.map(|s| s.to_ascii_lowercase()))
            .unwrap_or_else(|| "001".into())
    }
}

fn subdivision_region(subdivision: &str) -> Option<&str> {
    let first = subdivision.get(..2)?;
    let len = if alpha(first) { 2 } else { 3 };
    let prefix = subdivision.get(..len)?;
    (subdivision.len() > len && region(prefix)).then_some(prefix)
}

fn canonical_type(key: &str, value: &str, unicode: bool) -> String {
    let alias = lookup(tables::TYPE_ALIASES, &format!("{key}-{value}")).unwrap_or(value);
    let alias = if matches!(key, "rg" | "sd") {
        lookup(tables::SUBDIVISION_ALIASES, alias)
            .and_then(|s| s.split(' ').next())
            .unwrap_or(alias)
    } else {
        alias
    };
    if unicode && alias == "true" {
        String::new()
    } else if matches!(key, "rg" | "sd") && region(alias) {
        format!("{alias}zzzz")
    } else {
        alias.into()
    }
}

fn transform(mut parts: &[&str]) -> Result<String, LocaleError> {
    let mut text = String::new();
    let is_key = |s: &str| {
        let b = s.as_bytes();
        b.len() == 2 && b[0].is_ascii_alphabetic() && b[1].is_ascii_digit()
    };
    if !is_key(parts[0]) {
        let mut base = LanguageId::take(&mut parts)?;
        base.canonicalize();
        text = base.to_string().to_ascii_lowercase();
    }
    let mut fields = BTreeMap::new();
    while let Some((&key, rest)) = parts.split_first() {
        let end = rest.iter().position(|s| is_key(s)).unwrap_or(rest.len());
        if !is_key(key) || end == 0 || !rest[..end].iter().all(|s| type_part(s)) {
            return Err(LocaleError);
        }
        fields
            .entry(key)
            .or_insert_with(|| canonical_type(key, &rest[..end].join("-"), false));
        parts = &rest[end..];
    }
    for (key, value) in fields {
        if !text.is_empty() {
            text.push('-');
        }
        let _ = write!(text, "{key}-{value}");
    }
    Ok(text)
}

impl fmt::Display for Locale {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.base.fmt(f)?;
        for (singleton, text) in self.extensions.range(..'u') {
            write!(f, "-{singleton}-{text}")?;
        }
        if !self.attributes.is_empty() || !self.keywords.is_empty() {
            f.write_str("-u")?;
            for attribute in &self.attributes {
                write!(f, "-{attribute}")?;
            }
            for (key, value) in &self.keywords {
                write!(f, "-{key}")?;
                if !value.is_empty() {
                    write!(f, "-{value}")?;
                }
            }
        }
        for (singleton, text) in self.extensions.range('v'..) {
            write!(f, "-{singleton}-{text}")?;
        }
        if let Some(private) = &self.private {
            write!(f, "-x-{private}")?;
        }
        Ok(())
    }
}
