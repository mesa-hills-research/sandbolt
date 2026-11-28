use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use crate::frontmatter::Metadata;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Mode {
    #[default]
    DefaultSloppy,
    DefaultStrict,
    Sloppy,
    Strict,
    Both,
}

impl Mode {
    pub(crate) fn variants(self, metadata: &Metadata) -> &'static [bool] {
        let sloppy = metadata.flag("noStrict") || metadata.flag("raw");
        let strict = metadata.flag("onlyStrict");
        match self {
            Self::DefaultSloppy if strict => &[true],
            Self::DefaultStrict if !sloppy => &[true],
            Self::DefaultSloppy | Self::DefaultStrict => &[false],
            Self::Strict if !sloppy => &[true],
            Self::Sloppy if !strict => &[false],
            Self::Both if metadata.flag("module") => &[false],
            Self::Both if sloppy && strict => &[],
            Self::Both if sloppy => &[false],
            Self::Both if strict => &[true],
            Self::Both => &[false, true],
            _ => &[],
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct Config {
    /// The directory that test names, module names and the suite's paths are relative to: the
    /// Test262 checkout when the config names one, and the config's own directory otherwise.
    pub root: PathBuf,
    /// The Test262 checkout, from `test262dir` or `--test262`.
    pub test262: Option<PathBuf>,
    /// The full commit hash of Test262 that the config pins.
    pub revision: Option<String>,
    pub expect_file: Option<PathBuf>,
    #[cfg(feature = "intl")]
    intl_expect_file: Option<PathBuf>,
    pub mode: Mode,
    pub local: bool,
    pub verbose: usize,
    pub skip_async: bool,
    pub skip_module: bool,
    pub harness: Option<PathBuf>,
    pub error_file: Option<PathBuf>,
    pub harness_excludes: BTreeSet<String>,
    pub features: BTreeSet<String>,
    pub skip_features: BTreeSet<String>,
    pub directories: Vec<PathBuf>,
    pub tests: Vec<PathBuf>,
    heap_overrides: BTreeMap<PathBuf, usize>,
    exclude_files: BTreeSet<PathBuf>,
    exclude_dirs: Vec<(PathBuf, bool)>,
}

/// The paths of the suite as the config gives them, resolved once the root is known.
#[derive(Default)]
struct Suite {
    directories: Vec<String>,
    harness: Option<String>,
    tests: Vec<String>,
    excludes: Vec<String>,
    heap_overrides: Vec<(String, usize)>,
}

#[derive(Clone, Copy, Default)]
enum Section {
    #[default]
    Other,
    Config,
    Exclude,
    Features,
    Tests,
    HeapMiB,
}

impl Config {
    /// Reads a config. `test262` is a checkout that replaces the config's `test262dir`.
    pub(crate) fn load(path: &Path, test262: Option<&Path>) -> Result<Self, String> {
        let cwd = env::current_dir().map_err(|error| error.to_string())?;
        let path = normalize(&cwd.join(path));
        let dir = path.parent().unwrap_or(&cwd).to_owned();
        let mut config = Self {
            root: dir.clone(),
            ..Self::default()
        };
        let mut suite = Suite::default();
        let text = read(&path)?;
        let mut section = Section::Other;
        for (index, line) in text.lines().enumerate() {
            let Some(line) = entry(line) else { continue };
            if let Some(header) = line.strip_prefix('[') {
                section = match header.split(']').next().unwrap_or_default() {
                    "config" => Section::Config,
                    "exclude" => Section::Exclude,
                    "features" => Section::Features,
                    "tests" => Section::Tests,
                    "heap-mib" => Section::HeapMiB,
                    _ => Section::Other,
                };
                continue;
            }
            let (key, value) = line
                .split_once('=')
                .map_or((line, None), |(key, value)| (key, Some(value.trim())));
            match section {
                Section::Config => {
                    let value = value.ok_or_else(|| {
                        format!("{}:{}: expected name=value", path.display(), index + 1)
                    })?;
                    config
                        .setting(key, value, &dir, &mut suite)
                        .map_err(|error| format!("{}:{}: {error}", path.display(), index + 1))?;
                }
                Section::Exclude => suite.excludes.push(key.into()),
                Section::Features => {
                    // The reference compares the entire value, including any inline comment.
                    let set = if matches!(value, None | Some("yes" | "!tcc")) {
                        &mut config.features
                    } else {
                        &mut config.skip_features
                    };
                    set.insert(key.into());
                }
                Section::Tests => suite.tests.push(key.into()),
                Section::HeapMiB => {
                    let limit = value
                        .and_then(|text| text.parse::<usize>().ok())
                        .filter(|&mib| mib > 0)
                        .and_then(|mib| mib.checked_mul(1024 * 1024))
                        .ok_or_else(|| {
                            format!(
                                "{}:{}: expected path=MiB with a positive heap size",
                                path.display(),
                                index + 1
                            )
                        })?;
                    suite.heap_overrides.push((key.trim_end().into(), limit));
                }
                Section::Other => {}
            }
        }
        #[cfg(feature = "intl")]
        if let Some(path) = config.intl_expect_file.take() {
            config.expect_file = Some(path);
        }
        if let Some(checkout) = test262 {
            if config.test262.is_none() {
                return Err(format!(
                    "{}: --test262 needs a config that names its checkout with test262dir",
                    path.display()
                ));
            }
            config.test262 = Some(normalize(&cwd.join(checkout)));
        }
        if let Some(checkout) = &config.test262 {
            config.root.clone_from(checkout);
        }
        let root = config.root.clone();
        let resolve = |relative: &String| normalize(&root.join(relative));
        config.directories = suite.directories.iter().map(resolve).collect();
        config.harness = suite.harness.as_ref().map(resolve);
        config.tests = suite.tests.iter().map(resolve).collect();
        config.heap_overrides = suite
            .heap_overrides
            .into_iter()
            .map(|(name, heap)| (resolve(&name), heap))
            .collect();
        for name in &suite.excludes {
            config.exclude(&root, name);
        }
        Ok(config)
    }

    fn setting(
        &mut self,
        key: &str,
        value: &str,
        dir: &Path,
        suite: &mut Suite,
    ) -> Result<(), String> {
        match key {
            "local" => self.local = value == "yes",
            "test262dir" => self.test262 = Some(normalize(&dir.join(value))),
            "revision" => {
                if value.len() != 40
                    || !value
                        .bytes()
                        .all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
                {
                    return Err(format!(
                        "revision {value} is not a full commit hash (40 lowercase hex digits)"
                    ));
                }
                self.revision = Some(value.into());
            }
            "expectfile" => self.expect_file = Some(normalize(&dir.join(value))),
            "expectfile-intl" => {
                #[cfg(feature = "intl")]
                {
                    self.intl_expect_file = Some(normalize(&dir.join(value)));
                }
            }
            "testdir" => suite.directories.push(value.into()),
            "harnessdir" => suite.harness = Some(value.into()),
            "errorfile" => self.error_file = Some(normalize(&dir.join(value))),
            "harnessexclude" => self.harness_excludes.extend(words(value)),
            "features" => self.features.extend(words(value)),
            "skip-features" => self.skip_features.extend(words(value)),
            "mode" => {
                self.mode = match value {
                    "default" | "default-nostrict" => Mode::DefaultSloppy,
                    "default-strict" => Mode::DefaultStrict,
                    "nostrict" => Mode::Sloppy,
                    "strict" => Mode::Strict,
                    "all" | "both" => Mode::Both,
                    _ => return Err(format!("unknown test mode {value}")),
                }
            }
            "strict" if matches!(value, "no" | "skip") => self.mode = Mode::Sloppy,
            "nostrict" if matches!(value, "no" | "skip") => self.mode = Mode::Strict,
            "strict" | "nostrict" => {}
            "async" => self.skip_async = value != "yes",
            "module" => self.skip_module = value != "yes",
            "verbose" => self.verbose = self.verbose.max(value.matches("yes").count()),
            "excludefile" => {
                let path = normalize(&dir.join(value));
                let base = path.parent().unwrap_or(Path::new(""));
                for name in read(&path)?.lines().filter_map(entry) {
                    self.exclude(base, name);
                }
            }
            _ => suite.excludes.push(key.into()),
        }
        Ok(())
    }

    fn exclude(&mut self, base: &Path, name: &str) {
        if name.ends_with('/') {
            let (name, include) = name.strip_prefix('!').map_or((name, false), |p| (p, true));
            self.exclude_dirs
                .push((normalize(&base.join(name)), include));
        } else {
            self.exclude_files.insert(normalize(&base.join(name)));
        }
    }

    pub(crate) fn excluded(&self, path: &Path) -> bool {
        let mut include = 0;
        let mut exclude = 0;
        for (dir, is_include) in &self.exclude_dirs {
            if path.starts_with(dir) {
                let depth = dir.components().count();
                let bound = if *is_include {
                    &mut include
                } else {
                    &mut exclude
                };
                *bound = (*bound).max(depth);
            }
        }
        self.exclude_files.contains(path) || exclude > include
    }

    #[cfg(feature = "integrated-runtime")]
    pub(crate) fn heap_override(&self, path: &Path) -> Option<usize> {
        self.heap_overrides.get(path).copied()
    }

    pub(crate) fn name(&self, path: &Path) -> String {
        path.strip_prefix(&self.root)
            .unwrap_or(path)
            .to_string_lossy()
            .replace(std::path::MAIN_SEPARATOR, "/")
    }
}

pub(crate) fn normalize(path: &Path) -> PathBuf {
    let mut result = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if result
                    .components()
                    .next_back()
                    .is_some_and(|p| matches!(p, Component::Normal(_)))
                {
                    result.pop();
                } else if !result.has_root() {
                    result.push("..");
                }
            }
            component => result.push(component.as_os_str()),
        }
    }
    result
}

/// The commit checked out in a Test262 checkout. Only the checkout's own repository counts, so a
/// copy inside another repository has no revision.
pub(crate) fn checkout_revision(dir: &Path) -> Option<String> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["--git-dir=.git", "rev-parse", "--verify", "HEAD"])
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

pub(crate) fn read(path: &Path) -> Result<String, String> {
    fs::read_to_string(path).map_err(|error| format!("{}: {error}", path.display()))
}

fn entry(line: &str) -> Option<&str> {
    let line = line.trim();
    (!line.is_empty() && !line.starts_with(['#', ';'])).then_some(line)
}

fn words(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(|c: char| c.is_whitespace() || c == ',')
        .filter(|word| !word.is_empty())
        .map(str::to_owned)
}

pub(crate) struct Options {
    pub config: PathBuf,
    pub test262: Option<PathBuf>,
    pub all_modes: bool,
    pub memory: usize,
    pub filter: Option<String>,
    pub threads: usize,
    pub timeout: Duration,
    pub phase_strict: bool,
    pub diff_errors: bool,
    pub summary_by_dir: bool,
    pub update_errors: bool,
    pub fail_on_regression: bool,
    pub check_expected: bool,
    pub update_expected: bool,
    pub limit: Option<usize>,
}

pub(crate) const HELP: &str = "Usage: sandbolt-test262 [options]\n\
  -c FILE              Read test262.conf or tests.conf (default: test262.conf)\n\
  --test262 DIR        Run the Test262 checkout in DIR instead of the config's test262dir\n\
  -a                   Run strict and non-strict variants\n\
  -m                   Show retained engine heap usage (-mm adds min/max)\n\
  -f FILTER            Run paths containing FILTER\n\
  -j THREADS           Set the worker count (default: available cores)\n\
  --timeout-ms MS       Limit each execution (default: 10000)\n\
  --phase-strict       Score negative tests by error type and phase in failure\n\
                       details, summaries and the expected-failures check\n\
  --diff-errors        Compare failures with the configured error file\n\
  --summary-by-dir     Group failures by directory\n\
  --update-errors      Write the current failures to the configured error file\n\
  --fail-on-regression Exit nonzero on new or changed failures\n\
  --check-expected     Compare failures with the configured expected failures, and exit\n\
                       nonzero on an unexpected failure, a timeout or crash, or an\n\
                       expected failure that passes\n\
  --update-expected    Rewrite the expected failures to match this run, keeping their reasons\n\
  --limit N            Run at most N matching test files\n\
  -h, --help           Show this help";

impl Options {
    pub(crate) fn parse(args: impl IntoIterator<Item = String>) -> Result<Option<Self>, String> {
        let mut options = Self {
            config: "test262.conf".into(),
            test262: None,
            all_modes: false,
            memory: 0,
            filter: None,
            threads: std::thread::available_parallelism().map_or(1, usize::from),
            timeout: Duration::from_secs(10),
            phase_strict: false,
            diff_errors: false,
            summary_by_dir: false,
            update_errors: false,
            fail_on_regression: false,
            check_expected: false,
            update_expected: false,
            limit: None,
        };
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            let mut value = || args.next().ok_or_else(|| format!("{arg} needs a value"));
            match arg.as_str() {
                "-h" | "--help" => return Ok(None),
                "-c" => options.config = value()?.into(),
                "--test262" => options.test262 = Some(value()?.into()),
                "-a" => options.all_modes = true,
                "-m" => options.memory += 1,
                "-mm" => options.memory += 2,
                "-f" => options.filter = Some(value()?),
                "-j" => options.threads = number(&arg, &value()?, false)?,
                "--timeout-ms" => {
                    options.timeout = Duration::from_millis(number(&arg, &value()?, false)?)
                }
                "--limit" => options.limit = Some(number(&arg, &value()?, true)?),
                "--phase-strict" => options.phase_strict = true,
                "--diff-errors" => options.diff_errors = true,
                "--summary-by-dir" => options.summary_by_dir = true,
                "--update-errors" | "-u" => options.update_errors = true,
                "--fail-on-regression" => options.fail_on_regression = true,
                "--check-expected" => options.check_expected = true,
                "--update-expected" => options.update_expected = true,
                _ => return Err(format!("unknown option {arg}. See --help.")),
            }
        }
        Ok(Some(options))
    }
}

fn number<T: std::str::FromStr + Default + PartialOrd>(
    arg: &str,
    value: &str,
    zero: bool,
) -> Result<T, String> {
    value
        .parse::<T>()
        .ok()
        .filter(|n| zero || *n > T::default())
        .ok_or_else(|| format!("invalid value for {arg}: {value}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::Scratch;

    #[test]
    fn config_paths_features_and_exclusions() {
        let tree = Scratch::new();
        let path = tree.write("config/test262.conf", "[config]\nmode=default-strict\nlocal=yes\nasync=no\nmodule=no\nharnessdir=harness\nharnessexclude=a.js,b.js\nfeatures=a b\nskip-features=old\nexcludefile=lists/skips.txt\nverbose=yes yes\ntestdir=cases\nerrorfile=errors.txt\n[features]\npresent\nabsent=skip\nAtomics=!tcc\nWithComment=!tcc # reason\n[exclude]\ncases/\n!cases/keep/\ncases/keep/specific.js\n[tests]\ncases/keep/one.js\n");
        tree.write(
            "config/lists/skips.txt",
            "# comment\n../cases/keep/two.js\n",
        );
        let config = Config::load(&path, None).unwrap();
        assert!(config.local && config.skip_async && config.skip_module);
        assert_eq!(config.mode, Mode::DefaultStrict);
        assert_eq!(
            config.features,
            ["Atomics", "a", "b", "present"].map(String::from).into()
        );
        assert_eq!(
            config.skip_features,
            ["WithComment", "absent", "old"].map(String::from).into()
        );
        assert_eq!(config.harness_excludes.len(), 2);
        assert_eq!(config.verbose, 2);
        assert_eq!(config.error_file, Some(config.root.join("errors.txt")));
        assert_eq!(config.directories, [config.root.join("cases")]);
        assert_eq!(config.name(&config.tests[0]), "cases/keep/one.js");
        for path in [
            "cases/skip.js",
            "cases/keep/specific.js",
            "cases/keep/two.js",
        ] {
            assert!(config.excluded(&config.root.join(path)), "{path}");
        }
        assert!(!config.excluded(&config.tests[0]));
        assert!(!config.excluded(&config.root.join("cases-too/one.js")));
    }

    #[test]
    fn a_checkout_roots_the_suite_and_the_config_roots_its_files() {
        let tree = Scratch::new();
        let path = tree.write(
            "repo/conf/test262.conf",
            "[config]\ntestdir=test\nharnessdir=harness\nexpectfile=expected.txt\nerrorfile=errors.txt\ntest262dir=../checkout\nrevision=2e58f87d8350ad51224617a041c6e041d52f8444\n[exclude]\ntest/skip/\n[tests]\ntest/one.js\n",
        );
        let config = Config::load(&path, None).unwrap();
        let checkout = tree.0.join("repo/checkout");
        assert_eq!(config.test262.as_ref(), Some(&checkout));
        assert_eq!(config.root, checkout);
        assert_eq!(config.directories, [checkout.join("test")]);
        assert_eq!(config.harness, Some(checkout.join("harness")));
        assert_eq!(config.name(&config.tests[0]), "test/one.js");
        assert!(config.excluded(&checkout.join("test/skip/a.js")));
        assert_eq!(
            config.expect_file,
            Some(tree.0.join("repo/conf/expected.txt"))
        );
        assert_eq!(config.error_file, Some(tree.0.join("repo/conf/errors.txt")));
        assert_eq!(
            config.revision.as_deref(),
            Some("2e58f87d8350ad51224617a041c6e041d52f8444")
        );
        let other = tree.0.join("elsewhere");
        let config = Config::load(&path, Some(&other)).unwrap();
        assert_eq!(config.root, other);
        assert_eq!(config.directories, [other.join("test")]);
        assert_eq!(
            config.expect_file,
            Some(tree.0.join("repo/conf/expected.txt"))
        );
        let plain = tree.write("plain.conf", "[config]\ntestdir=test\n");
        let error = Config::load(&plain, Some(&other)).unwrap_err();
        assert!(
            error.ends_with("--test262 needs a config that names its checkout with test262dir")
        );
        for revision in ["2e58f87", "2E58F87D8350AD51224617A041C6E041D52F8444"] {
            let short = tree.write("short.conf", format!("[config]\nrevision={revision}\n"));
            let error = Config::load(&short, None).unwrap_err();
            assert!(error.contains("is not a full commit hash"), "{error}");
        }
    }

    #[test]
    fn the_pinned_config_names_its_checkout_revision_and_list() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let path = dir.join("test262.conf");
        let config = Config::load(&path, None).unwrap();
        assert_eq!(config.test262, Some(dir.join("test262")));
        assert_eq!(config.directories, [dir.join("test262/test")]);
        assert_eq!(config.harness, Some(dir.join("test262/harness")));
        assert_eq!(config.mode, Mode::Both);
        assert!(!config.skip_async && !config.skip_module);
        assert!(config.skip_features.is_empty() && !config.features.is_empty());
        // fetch-test262.sh reads the one line that starts with revision=.
        let text = read(&path).unwrap();
        let pins: Vec<_> = text
            .lines()
            .filter_map(|line| line.strip_prefix("revision="))
            .collect();
        assert_eq!(pins, [config.revision.as_deref().unwrap()]);
        let list = config.expect_file.unwrap();
        let name = if cfg!(feature = "intl") {
            "expected-failures-intl.txt"
        } else {
            "expected-failures.txt"
        };
        assert_eq!(list, dir.join(name));
        crate::expected::Expectations::parse(&read(&list).unwrap()).unwrap();
    }

    #[test]
    fn a_directory_without_its_own_repository_has_no_revision() {
        let tree = Scratch::new();
        assert_eq!(checkout_revision(&tree.0), None);
    }

    #[test]
    fn cli() {
        let parse = |input: &str| Options::parse(input.split_whitespace().map(str::to_owned));
        let options = parse("-c another.conf --test262 suite -a -m -f check -j 4 --timeout-ms 29 --phase-strict --diff-errors --summary-by-dir --update-errors --fail-on-regression --check-expected --update-expected --limit 0").unwrap().unwrap();
        assert_eq!(options.config, Path::new("another.conf"));
        assert_eq!(options.test262.as_deref(), Some(Path::new("suite")));
        assert!(options.check_expected && options.update_expected);
        assert!(options.all_modes);
        assert_eq!(options.memory, 1);
        assert_eq!(options.filter.as_deref(), Some("check"));
        assert_eq!(options.threads, 4);
        assert_eq!(options.timeout, Duration::from_millis(29));
        assert!(options.phase_strict && options.diff_errors && options.summary_by_dir);
        assert!(options.update_errors && options.fail_on_regression);
        assert_eq!(options.limit, Some(0));
        assert!(parse("-j 0").is_err());
        assert!(parse("-f").is_err());
        assert!(parse("--help").unwrap().is_none());
    }

    #[test]
    #[ignore = "set QUICKJS_REF to the reference checkout"]
    fn pinned_configs() {
        let root = PathBuf::from(env::var_os("QUICKJS_REF").unwrap());
        let config = Config::load(&root.join("test262.conf"), None).unwrap();
        assert_eq!(config.mode, Mode::DefaultSloppy);
        assert!(!config.local && !config.skip_async && !config.skip_module);
        assert_eq!(config.features.len(), 168);
        assert_eq!(config.skip_features.len(), 30);
        assert_eq!(config.exclude_files.len(), 17);
        assert_eq!(config.exclude_dirs.len(), 3);
        assert!(config.tests.is_empty());
        let local = Config::load(&root.join("tests.conf"), None).unwrap();
        assert!(local.local);
        assert_eq!(local.features, ["skip-if-tcc".into()].into());
        assert!(local.skip_features.is_empty());
        assert_eq!(local.exclude_files.len(), 9);
        assert_eq!(local.exclude_dirs.len(), 0);
        assert!(local.tests.is_empty());
    }
}
