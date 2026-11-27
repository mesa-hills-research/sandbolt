//! The expected-failures file: the Test262 files that fail at the pinned revision, each under the
//! reason it fails.
//!
//! An entry is a path relative to the checkout, such as `test/built-ins/Array/from.js`. It covers
//! every mode the file runs in, unless `strict` or `non-strict` after it limits it to one. A path
//! that ends in `/` covers every file beneath it in every mode. The comment lines above entries
//! give their reason, and the first of them names it. Blank lines and comments are kept as they
//! are when the file is updated.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use crate::report::{Execution, Failure, Key};

/// A set of modes: non-strict, strict or both.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Modes(u8);

impl Modes {
    const NON_STRICT: Self = Self(1);
    const STRICT: Self = Self(2);
    const ALL: Self = Self(3);

    fn of(strict: bool) -> Self {
        if strict {
            Self::STRICT
        } else {
            Self::NON_STRICT
        }
    }

    fn contains(self, strict: bool) -> bool {
        self.0 & Self::of(strict).0 != 0
    }

    fn insert(&mut self, strict: bool) {
        self.0 |= Self::of(strict).0;
    }

    fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// How the modes read in a message, for a file that ran in `ran`.
    fn describe(self, ran: Self) -> &'static str {
        match self {
            _ if self == ran => "",
            Self::STRICT => " in strict mode",
            Self::NON_STRICT => " in non-strict mode",
            _ => "",
        }
    }
}

#[derive(Debug)]
enum Line {
    Blank,
    Comment { text: String, reason: usize },
    Entry(Entry),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Entry {
    path: String,
    modes: Modes,
    reason: usize,
}

impl Entry {
    fn is_directory(&self) -> bool {
        self.path.ends_with('/')
    }

    fn write(&self, text: &mut String) {
        let mode = match self.modes {
            Modes::STRICT => " strict",
            Modes::NON_STRICT => " non-strict",
            _ => "",
        };
        writeln!(text, "{}{mode}", self.path).unwrap();
    }
}

#[derive(Debug, Default)]
pub(crate) struct Expectations {
    lines: Vec<Line>,
    /// The first comment line of each reason, without its `#`.
    reasons: Vec<String>,
    /// The line of each entry, by its path.
    entries: HashMap<String, usize>,
}

/// A file that an entry expects to fail, and that passed in some or all of those modes.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Passing {
    pub path: String,
    modes: Modes,
    ran: Modes,
}

impl Passing {
    pub(crate) fn row(&self) -> String {
        format!(
            "{}: passes{}, and is listed as an expected failure",
            self.path,
            self.modes.describe(self.ran)
        )
    }
}

/// How a run compares with the expected failures.
#[derive(Debug, Default)]
pub(crate) struct Check {
    /// The failures that no entry expects, in run order.
    pub unexpected: Vec<(Key, Failure)>,
    /// The executions that timed out or that the runner couldn't finish, in run order. An entry
    /// never expects one, since it says nothing about how the engine handles the test.
    pub unfinished: Vec<(Key, Failure)>,
    /// The expected failures that passed, in run order.
    pub passing: Vec<Passing>,
    /// The entries whose path names no file of the suite, in file order.
    pub missing: Vec<String>,
    /// Each reason that some failure fell under, with the count of its files that failed.
    pub reasons: Vec<(String, usize)>,
    /// The count of files that failed as expected.
    pub expected_files: usize,
}

impl Check {
    pub(crate) fn clean(&self) -> bool {
        self.unexpected.is_empty()
            && self.unfinished.is_empty()
            && self.passing.is_empty()
            && self.missing.is_empty()
    }
}

/// What an update changed.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Update {
    pub text: String,
    /// Entries removed because their files pass or are gone.
    pub removed: usize,
    /// Entries narrowed or widened to the modes that fail, and directories split into files.
    pub changed: usize,
    /// Entries added for failures no entry expected.
    pub added: usize,
}

/// The modes a file ran in and the modes it failed in.
#[derive(Clone, Copy, Default)]
struct Run {
    ran: Modes,
    failing: Modes,
}

impl Run {
    /// The modes an entry for this file covers after an update, or none when the file passes.
    fn entry_modes(self) -> Option<Modes> {
        if self.failing.is_empty() {
            None
        } else if self.failing == self.ran {
            Some(Modes::ALL)
        } else {
            Some(self.failing)
        }
    }
}

pub(crate) const ADDED_REASON: &str =
    "# Failures that no entry expected, added by --update-expected. Move each under its reason.";

impl Expectations {
    pub(crate) fn parse(source: &str) -> Result<Self, String> {
        let mut result = Self::default();
        let mut in_comment = false;
        for (index, text) in source.lines().enumerate() {
            let number = index + 1;
            let line = text.trim();
            if line.is_empty() {
                in_comment = false;
                result.lines.push(Line::Blank);
                continue;
            }
            if let Some(comment) = line.strip_prefix('#') {
                if !in_comment {
                    result.reasons.push(comment.trim().to_owned());
                    in_comment = true;
                }
                result.lines.push(Line::Comment {
                    text: text.trim_end().to_owned(),
                    reason: result.reasons.len() - 1,
                });
                continue;
            }
            in_comment = false;
            let mut words = line.split_whitespace();
            let path = words.next().unwrap_or_default();
            let modes = match (words.next(), words.next()) {
                (None, _) => Modes::ALL,
                (Some("strict"), None) => Modes::STRICT,
                (Some("non-strict"), None) => Modes::NON_STRICT,
                _ => {
                    return Err(format!(
                        "line {number}: expected a path, alone or followed by strict or non-strict"
                    ));
                }
            };
            if path.ends_with('/') && modes != Modes::ALL {
                return Err(format!(
                    "line {number}: {path} is a directory, which covers every mode"
                ));
            }
            let Some(reason) = result.reasons.len().checked_sub(1) else {
                return Err(format!(
                    "line {number}: {path} has no reason. Give it one in a comment above it."
                ));
            };
            if result
                .entries
                .insert(path.to_owned(), result.lines.len())
                .is_some()
            {
                return Err(format!("line {number}: {path} is listed twice"));
            }
            result.lines.push(Line::Entry(Entry {
                path: path.to_owned(),
                modes,
                reason,
            }));
        }
        for path in result.entries.keys() {
            if let Some(directory) = directories(path).find(|dir| result.entries.contains_key(*dir))
            {
                return Err(format!(
                    "{path} is inside {directory}, which is listed already"
                ));
            }
        }
        Ok(result)
    }

    /// The entry that covers a file, if any.
    fn entry(&self, path: &str) -> Option<&Entry> {
        let line = self
            .entries
            .get(path)
            .or_else(|| directories(path).find_map(|directory| self.entries.get(directory)))?;
        match &self.lines[*line] {
            Line::Entry(entry) => Some(entry),
            _ => None,
        }
    }

    fn entries(&self) -> impl Iterator<Item = &Entry> {
        self.lines.iter().filter_map(|line| match line {
            Line::Entry(entry) => Some(entry),
            _ => None,
        })
    }

    /// Compares a run with the entries, scoring each execution as `failure(phase_strict)` does.
    /// `suite` names every file in the test directories, run or not, so that entries for files
    /// that are gone stand out.
    pub(crate) fn check(
        &self,
        executions: &[Execution],
        suite: &[String],
        phase_strict: bool,
    ) -> Check {
        let mut check = Check::default();
        let mut expected_files = vec![0; self.reasons.len()];
        let mut runs: Vec<(&str, Run, Modes)> = Vec::new();
        let mut counted: Option<&str> = None;
        for execution in executions {
            let key = &execution.key;
            if runs.last().is_none_or(|(path, ..)| *path != key.path) {
                runs.push((&key.path, Run::default(), Modes::default()));
            }
            let (_, run, passing) = runs.last_mut().unwrap();
            run.ran.insert(key.strict);
            let failure = execution.failure(phase_strict);
            if !execution.finished() {
                check
                    .unfinished
                    .extend(failure.map(|failure| (key.clone(), failure)));
                continue;
            }
            let entry = self
                .entry(&key.path)
                .filter(|entry| entry.modes.contains(key.strict));
            if entry.is_some() && failure.is_none() {
                passing.insert(key.strict);
            }
            match (entry, failure) {
                (None, Some(failure)) => check.unexpected.push((key.clone(), failure)),
                (Some(entry), Some(_)) if counted != Some(key.path.as_str()) => {
                    counted = Some(&key.path);
                    expected_files[entry.reason] += 1;
                    check.expected_files += 1;
                }
                _ => {}
            }
        }
        check.passing = runs
            .into_iter()
            .filter(|(_, _, passing)| !passing.is_empty())
            .map(|(path, run, modes)| Passing {
                path: path.into(),
                modes,
                ran: run.ran,
            })
            .collect();
        let suite = SuiteIndex::new(suite);
        check.missing = self
            .entries()
            .filter(|entry| !suite.contains(&entry.path))
            .map(|entry| entry.path.clone())
            .collect();
        check.reasons = self
            .reasons
            .iter()
            .zip(expected_files)
            .filter(|(_, files)| *files > 0)
            .map(|(reason, files)| (reason.clone(), files))
            .collect();
        check
    }

    /// Rewrites the file to match a run that ran every mode, scoring each execution as
    /// `failure(phase_strict)` does. Entries for files that didn't run stay as they are. A run
    /// with an execution that didn't finish changes nothing, since that execution's failure says
    /// nothing about the engine.
    pub(crate) fn update(
        &self,
        executions: &[Execution],
        suite: &[String],
        phase_strict: bool,
    ) -> Result<Update, String> {
        let mut unfinished = executions.iter().filter(|run| !run.finished());
        if let Some(first) = unfinished.next() {
            let row = first
                .failure(phase_strict)
                .map(|failure| failure.row(&first.key))
                .unwrap_or_default();
            return Err(match unfinished.count() {
                0 => format!("left unchanged, because an execution didn't finish: {row}"),
                more => format!(
                    "left unchanged, because {} executions didn't finish, the first being {row}",
                    more + 1
                ),
            });
        }
        let mut order = Vec::new();
        let mut runs: HashMap<&str, Run> = HashMap::new();
        for execution in executions {
            let key = &execution.key;
            let run = runs.entry(&key.path).or_insert_with(|| {
                order.push(key.path.as_str());
                Run::default()
            });
            run.ran.insert(key.strict);
            if execution.failure(phase_strict).is_some() {
                run.failing.insert(key.strict);
            }
        }
        let index = SuiteIndex::new(suite);
        let mut update = Update::default();
        let mut had = vec![false; self.reasons.len()];
        let mut kept = vec![false; self.reasons.len()];
        let mut lines: Vec<Line> = Vec::with_capacity(self.lines.len());
        for line in &self.lines {
            let entry = match line {
                Line::Blank => {
                    lines.push(Line::Blank);
                    continue;
                }
                Line::Comment { text, reason } => {
                    lines.push(Line::Comment {
                        text: text.clone(),
                        reason: *reason,
                    });
                    continue;
                }
                Line::Entry(entry) => entry,
            };
            had[entry.reason] = true;
            let before = lines.len();
            if !index.contains(&entry.path) {
                update.removed += 1;
            } else if entry.is_directory() {
                let files: Vec<&str> = suite
                    .iter()
                    .map(String::as_str)
                    .filter(|file| file.starts_with(&entry.path))
                    .collect();
                let still_fails = |file: &&str| {
                    runs.get(file)
                        .is_none_or(|run| run.entry_modes() == Some(Modes::ALL))
                };
                if files.iter().all(still_fails) {
                    lines.push(Line::Entry(entry.clone()));
                } else {
                    update.changed += 1;
                    for file in files {
                        let modes = runs
                            .get(file)
                            .map_or(Some(Modes::ALL), |run| run.entry_modes());
                        if let Some(modes) = modes {
                            lines.push(Line::Entry(Entry {
                                path: file.into(),
                                modes,
                                reason: entry.reason,
                            }));
                        }
                    }
                }
            } else {
                match runs.get(entry.path.as_str()).map(|run| run.entry_modes()) {
                    None => lines.push(Line::Entry(entry.clone())),
                    Some(None) => update.removed += 1,
                    Some(Some(modes)) => {
                        if modes != entry.modes {
                            update.changed += 1;
                        }
                        lines.push(Line::Entry(Entry {
                            modes,
                            ..entry.clone()
                        }));
                    }
                }
            }
            kept[entry.reason] |= lines.len() > before;
        }
        let added: Vec<Entry> = order
            .into_iter()
            .filter(|path| self.entry(path).is_none())
            .filter_map(|path| {
                let modes = runs[path].entry_modes()?;
                Some(Entry {
                    path: path.into(),
                    modes,
                    reason: self.reasons.len(),
                })
            })
            .collect();
        update.added = added.len();
        if !added.is_empty() {
            lines.push(Line::Blank);
            lines.push(Line::Comment {
                text: ADDED_REASON.into(),
                reason: self.reasons.len(),
            });
            lines.extend(added.into_iter().map(Line::Entry));
            had.push(true);
            kept.push(true);
        }
        let mut text = String::new();
        let mut blank = true;
        for line in &lines {
            match line {
                Line::Blank => {
                    if !blank {
                        text.push('\n');
                        blank = true;
                    }
                }
                Line::Comment { reason, .. } if had[*reason] && !kept[*reason] => {}
                Line::Comment { text: comment, .. } => {
                    text.push_str(comment);
                    text.push('\n');
                    blank = false;
                }
                Line::Entry(entry) => {
                    entry.write(&mut text);
                    blank = false;
                }
            }
        }
        while text.ends_with("\n\n") {
            text.pop();
        }
        update.text = text;
        Ok(update)
    }
}

/// The directories above a path, from the top down, each ending in `/`.
fn directories(path: &str) -> impl Iterator<Item = &str> {
    path.match_indices('/')
        .map(|(end, _)| &path[..=end])
        .filter(move |directory| directory.len() < path.len())
}

/// The files of the suite and the directories above them.
struct SuiteIndex<'a> {
    files: HashSet<&'a str>,
    directories: HashSet<&'a str>,
}

impl<'a> SuiteIndex<'a> {
    fn new(suite: &'a [String]) -> Self {
        let files: HashSet<&str> = suite.iter().map(String::as_str).collect();
        let directories = files.iter().flat_map(|file| directories(file)).collect();
        Self { files, directories }
    }

    fn contains(&self, path: &str) -> bool {
        self.files.contains(path) || self.directories.contains(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frontmatter::Phase;
    use crate::report::{Exception, Outcome};

    fn run(path: &str, strict: bool, passes: bool) -> Execution {
        let outcome = if passes {
            Outcome::Complete
        } else {
            Outcome::Exception(Exception {
                phase: Phase::Runtime,
                name: Some("Test262Error".into()),
                message: format!("Test262Error: {path}"),
                line: 3,
            })
        };
        ended(path, strict, outcome)
    }

    fn ended(path: &str, strict: bool, outcome: Outcome) -> Execution {
        Execution {
            key: Key {
                path: path.into(),
                strict,
            },
            negative: None,
            outcome,
            heap_bytes: None,
            output: Vec::new(),
            test_line: 1,
        }
    }

    const LIST: &str = "# The format.\n\n# Feature A is missing.\n# It comes later.\ntest/a/\ntest/b/one.js\n\n# A strict-mode bug.\ntest/c/strict.js strict\n\n# Removed upstream.\ntest/gone.js\n";

    fn suite() -> Vec<String> {
        [
            "test/a/x.js",
            "test/a/y.js",
            "test/b/one.js",
            "test/b/two.js",
            "test/c/strict.js",
            "test/d/module.js",
            "test/d/new.js",
        ]
        .map(String::from)
        .into()
    }

    fn runs() -> Vec<Execution> {
        vec![
            run("test/a/x.js", false, false),
            run("test/a/x.js", true, false),
            run("test/a/y.js", false, false),
            run("test/a/y.js", true, true),
            run("test/b/one.js", false, false),
            run("test/b/one.js", true, false),
            run("test/b/two.js", false, true),
            run("test/b/two.js", true, false),
            run("test/c/strict.js", false, false),
            run("test/c/strict.js", true, false),
            run("test/d/module.js", false, false),
            run("test/d/new.js", false, true),
            run("test/d/new.js", true, true),
        ]
    }

    #[test]
    fn rejects_entries_without_reasons_and_overlaps() {
        for (source, error) in [
            ("test/a.js\n", "line 1: test/a.js has no reason"),
            (
                "# R\ntest/a.js\ntest/a.js strict\n",
                "line 3: test/a.js is listed twice",
            ),
            (
                "# R\ntest/a/\n\n# S\ntest/a/b/c.js\n",
                "test/a/b/c.js is inside test/a/",
            ),
            ("# R\ntest/a/ strict\n", "line 2: test/a/ is a directory"),
            ("# R\ntest/a.js loose\n", "line 2: expected a path"),
            ("# R\ntest/a.js strict extra\n", "line 2: expected a path"),
        ] {
            let message = Expectations::parse(source).unwrap_err();
            assert!(message.starts_with(error), "{message}");
        }
        let list = Expectations::parse(LIST).unwrap();
        assert_eq!(
            list.reasons,
            [
                "The format.",
                "Feature A is missing.",
                "A strict-mode bug.",
                "Removed upstream."
            ]
        );
        assert_eq!(list.entry("test/a/deep/z.js").unwrap().path, "test/a/");
        assert!(list.entry("test/ab/z.js").is_none());
        assert_eq!(list.entry("test/c/strict.js").unwrap().modes, Modes::STRICT);
    }

    #[test]
    fn check_finds_unexpected_failures_passes_and_missing_entries() {
        let list = Expectations::parse(LIST).unwrap();
        let check = list.check(&runs(), &suite(), false);
        let unexpected: Vec<_> = check
            .unexpected
            .iter()
            .map(|(key, failure)| failure.row(key))
            .collect();
        assert_eq!(
            unexpected,
            [
                "test/b/two.js:3: strict mode: Test262Error: test/b/two.js",
                "test/c/strict.js:3: Test262Error: test/c/strict.js",
                "test/d/module.js:3: Test262Error: test/d/module.js",
            ]
        );
        let passing: Vec<_> = check.passing.iter().map(Passing::row).collect();
        assert_eq!(
            passing,
            ["test/a/y.js: passes in strict mode, and is listed as an expected failure"]
        );
        assert_eq!(check.missing, ["test/gone.js"]);
        assert_eq!(
            check.reasons,
            [
                ("Feature A is missing.".into(), 3),
                ("A strict-mode bug.".into(), 1)
            ]
        );
        assert_eq!(check.expected_files, 4);
        assert!(!check.clean());
        let all_pass = [
            run("test/a/x.js", false, true),
            run("test/a/x.js", true, true),
        ];
        assert_eq!(
            list.check(&all_pass, &suite(), false).passing[0].row(),
            "test/a/x.js: passes, and is listed as an expected failure"
        );
    }

    #[test]
    fn the_heap_cap_can_be_expected_and_a_timeout_or_a_panic_cannot() {
        let list = Expectations::parse("# Too big.\ntest/a/\n").unwrap();
        let suite = ["test/a/x.js", "test/a/y.js"].map(String::from);
        let heap = [
            ended("test/a/x.js", false, Outcome::OutOfMemory),
            ended("test/a/x.js", true, Outcome::OutOfMemory),
        ];
        let check = list.check(&heap, &suite, false);
        assert!(check.clean(), "{check:?}");
        assert_eq!(check.expected_files, 1);
        assert!(list.update(&heap, &suite, false).is_ok());
        for cut_short in ["timed out after 10000 ms", "runner panicked: boom"] {
            let runs = [
                ended("test/a/x.js", false, Outcome::OutOfMemory),
                ended("test/a/y.js", true, Outcome::HostFailure(cut_short.into())),
            ];
            let check = list.check(&runs, &suite, false);
            let unfinished: Vec<_> = check
                .unfinished
                .iter()
                .map(|(key, failure)| failure.row(key))
                .collect();
            assert_eq!(
                unfinished,
                [format!("test/a/y.js:1: strict mode: {cut_short}")]
            );
            assert!(check.unexpected.is_empty() && check.passing.is_empty());
            assert_eq!(check.expected_files, 1);
            assert!(!check.clean());
            let error = list.update(&runs, &suite, false).unwrap_err();
            assert_eq!(
                error,
                format!(
                    "left unchanged, because an execution didn't finish: test/a/y.js:1: strict mode: {cut_short}"
                )
            );
        }
        let both = [
            ended("test/a/x.js", false, Outcome::HostFailure("one".into())),
            ended("test/a/x.js", true, Outcome::HostFailure("two".into())),
        ];
        assert_eq!(
            list.update(&both, &suite, false).unwrap_err(),
            "left unchanged, because 2 executions didn't finish, the first being test/a/x.js:1: one"
        );
    }

    #[test]
    fn check_and_update_use_the_score_they_are_given() {
        let late = Execution {
            negative: Some(crate::frontmatter::Negative {
                phase: Phase::Parse,
                error_type: "SyntaxError".into(),
            }),
            ..ended(
                "test/late.js",
                false,
                Outcome::Exception(Exception {
                    phase: Phase::Runtime,
                    name: Some("SyntaxError".into()),
                    message: "SyntaxError: thrown at run time".into(),
                    line: 5,
                }),
            )
        };
        let suite = ["test/late.js".to_owned()];
        let empty = Expectations::parse("").unwrap();
        let runs = [late];
        assert!(empty.check(&runs, &suite, false).clean());
        let check = empty.check(&runs, &suite, true);
        assert_eq!(
            check.unexpected[0].1.message,
            "expected SyntaxError during parse, got SyntaxError during runtime (SyntaxError: thrown at run time)"
        );
        assert_eq!(empty.update(&runs, &suite, false).unwrap().added, 0);
        let update = empty.update(&runs, &suite, true).unwrap();
        assert_eq!(update.text, format!("{ADDED_REASON}\ntest/late.js\n"));
        let listed = Expectations::parse(&update.text).unwrap();
        assert!(listed.check(&runs, &suite, true).clean());
        assert_eq!(
            listed.check(&runs, &suite, false).passing[0].row(),
            "test/late.js: passes, and is listed as an expected failure"
        );
    }

    #[test]
    fn update_keeps_reasons_and_lists_what_fails() {
        let list = Expectations::parse(LIST).unwrap();
        let update = list.update(&runs(), &suite(), false).unwrap();
        assert_eq!(
            update.text,
            format!(
                "# The format.\n\n# Feature A is missing.\n# It comes later.\ntest/a/x.js\ntest/a/y.js non-strict\ntest/b/one.js\n\n# A strict-mode bug.\ntest/c/strict.js\n\n{ADDED_REASON}\ntest/b/two.js strict\ntest/d/module.js\n"
            )
        );
        assert_eq!((update.removed, update.changed, update.added), (1, 2, 2));
        let updated = Expectations::parse(&update.text).unwrap();
        let check = updated.check(&runs(), &suite(), false);
        assert!(check.clean(), "{check:?}");
        assert_eq!(
            updated.update(&runs(), &suite(), false).unwrap().text,
            update.text
        );
    }

    #[test]
    fn update_leaves_what_did_not_run() {
        let list = Expectations::parse(LIST).unwrap();
        let partial = [
            run("test/a/x.js", false, false),
            run("test/a/x.js", true, false),
        ];
        let update = list.update(&partial, &suite(), false).unwrap();
        assert_eq!(
            update.text,
            "# The format.\n\n# Feature A is missing.\n# It comes later.\ntest/a/\ntest/b/one.js\n\n# A strict-mode bug.\ntest/c/strict.js strict\n"
        );
        assert_eq!((update.removed, update.changed, update.added), (1, 0, 0));
        let fixed = [
            run("test/a/y.js", false, true),
            run("test/a/y.js", true, true),
        ];
        let update = list.update(&fixed, &suite(), false).unwrap();
        assert!(
            update
                .text
                .contains("# It comes later.\ntest/a/x.js\ntest/b/one.js\n"),
            "{}",
            update.text
        );
        assert_eq!((update.removed, update.changed, update.added), (1, 1, 0));
    }
}
