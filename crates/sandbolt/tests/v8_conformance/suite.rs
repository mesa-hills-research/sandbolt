use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Suite {
    Intl,
    Mjsunit,
    Mozilla,
    WebKit,
}

impl Suite {
    pub(super) const ALL: [Self; 4] = [Self::Intl, Self::Mjsunit, Self::Mozilla, Self::WebKit];

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Intl => "intl",
            Self::Mjsunit => "mjsunit",
            Self::Mozilla => "mozilla",
            Self::WebKit => "webkit",
        }
    }

    fn dir(self) -> String {
        format!("test/{}", self.name())
    }

    pub(super) fn helpers(self, root: &Checkout, file: &str) -> io::Result<Vec<String>> {
        let paths = match self {
            Self::Intl => vec!["test/intl/assert.js".into(), "test/intl/utils.js".into()],
            Self::Mjsunit => vec!["test/mjsunit/mjsunit.js".into()],
            Self::WebKit => vec![],
            Self::Mozilla => {
                let mut paths = vec!["test/mozilla/mozilla-shell-emulation.js".into()];
                let mut prefix = self.dir();
                let dirs = file.rsplit_once('/').unwrap().0;
                for dir in dirs.strip_prefix("test/mozilla/").unwrap().split('/') {
                    prefix.push('/');
                    prefix.push_str(dir);
                    let shell = format!("{prefix}/shell.js");
                    if root.path(&shell)?.is_file() {
                        paths.push(shell);
                    }
                }
                paths
            }
        };
        Ok(paths)
    }

    fn excluded(self, relative: &str) -> bool {
        match self {
            Self::Intl => matches!(relative, "assert.js" | "utils.js"),
            Self::Mjsunit => matches!(relative, "mjsunit.js" | "mjsunit_numfuzz.js"),
            Self::Mozilla => {
                let mut parts = relative.split('/');
                parts.next() != Some("data")
                    || !matches!(
                        parts.next(),
                        Some(
                            "ecma"
                                | "ecma_2"
                                | "ecma_3"
                                | "js1_1"
                                | "js1_2"
                                | "js1_3"
                                | "js1_4"
                                | "js1_5"
                        )
                    )
                    || parts.any(|p| p == "CVS" || p.starts_with('.'))
                    || matches!(
                        relative.rsplit('/').next(),
                        Some("browser.js" | "shell.js" | "jsref.js" | "template.js")
                    )
            }
            Self::WebKit => relative.rsplit_once('/').is_some_and(|(dirs, _)| {
                dirs.split('/')
                    .any(|p| p == "resources" || p.starts_with('.'))
            }),
        }
    }

    pub(super) fn discover(self, root: &Checkout, filter: &str) -> io::Result<Vec<String>> {
        fn walk(
            suite: Suite,
            root: &Checkout,
            dir: &str,
            filter: &str,
            files: &mut Vec<String>,
        ) -> io::Result<()> {
            for entry in fs::read_dir(root.path(dir)?)? {
                let entry = entry?;
                let name = entry
                    .file_name()
                    .into_string()
                    .map_err(|name| io::Error::other(format!("Non-UTF-8 V8 path {name:?}")))?;
                let file = format!("{dir}/{name}");
                let kind = entry.file_type()?;
                if kind.is_dir() {
                    if suite != Suite::Mozilla || !(name == "CVS" || name.starts_with('.')) {
                        walk(suite, root, &file, filter, files)?;
                    }
                } else if kind.is_file()
                    && file.contains(filter)
                    && (name.ends_with(".js") || name.ends_with(".mjs"))
                {
                    let relative = file.splitn(3, '/').nth(2).unwrap();
                    if !suite.excluded(relative) {
                        files.push(file);
                    }
                }
            }
            Ok(())
        }

        let mut files = Vec::new();
        let dir = self.dir();
        let dir = if self == Self::Mozilla {
            format!("{dir}/data")
        } else {
            dir
        };
        walk(self, root, &dir, filter, &mut files)?;
        files.sort_unstable();
        Ok(files)
    }
}

pub(super) struct Checkout(PathBuf);

impl Checkout {
    pub(super) fn open(dir: &Path) -> io::Result<Self> {
        Ok(Self(dir.canonicalize()?))
    }

    pub(super) fn verify(&self) -> io::Result<()> {
        fn check(path: &Path, revision: &str) -> io::Result<()> {
            let git = |args: &[&str]| -> io::Result<Vec<u8>> {
                let output = Command::new("git").current_dir(path).args(args).output()?;
                if !output.status.success() {
                    return Err(io::Error::other(
                        String::from_utf8_lossy(&output.stderr).trim(),
                    ));
                }
                Ok(output.stdout)
            };
            let head = git(&["rev-parse", "--verify", "HEAD"])?;
            let head = String::from_utf8_lossy(&head);
            if head.trim() != revision {
                return Err(io::Error::other(format!(
                    "{} is at {}, not {revision}. Run fetch-v8.sh with a fresh directory.",
                    path.display(),
                    head.trim()
                )));
            }
            if !git(&["status", "--porcelain", "--untracked-files=no"])?.is_empty() {
                return Err(io::Error::other(format!(
                    "{} has tracked changes. Use a clean checkout.",
                    path.display()
                )));
            }
            Ok(())
        }
        check(&self.0, include_str!("v8-revision.txt").trim())?;
        let deps = self.source("DEPS")?;
        let revision = deps
            .lines()
            .find(|line| line.contains("/mozilla-tests.git'"))
            .and_then(|line| line.rsplit('\'').nth(1))
            .ok_or_else(|| io::Error::other("No Mozilla data revision in V8 DEPS"))?;
        check(&self.path("test/mozilla/data")?, revision)
    }

    // Resolve fixture reads without letting a test escape the pinned checkout.
    pub(super) fn path(&self, file: &str) -> io::Result<PathBuf> {
        let path = Path::new(file);
        let mut relative = PathBuf::new();
        for component in path.components() {
            match component {
                Component::Normal(part) => relative.push(part),
                Component::CurDir => {}
                Component::ParentDir if relative.pop() => {}
                _ => {
                    return Err(io::Error::other(format!(
                        "Path outside V8 checkout: {file}"
                    )));
                }
            }
        }
        let resolved = self.0.join(relative);
        match resolved.canonicalize() {
            Ok(path) if path.starts_with(&self.0) => Ok(path),
            Ok(_) => Err(io::Error::other(format!(
                "Path outside V8 checkout: {file}"
            ))),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(resolved),
            Err(error) => Err(error),
        }
    }

    pub(super) fn relative(&self, path: &Path) -> Option<String> {
        Some(
            path.strip_prefix(&self.0)
                .ok()?
                .to_str()?
                .replace('\\', "/"),
        )
    }

    pub(super) fn read(&self, file: &str) -> io::Result<Vec<u8>> {
        fs::read(self.path(file)?)
            .map_err(|error| io::Error::new(error.kind(), format!("{file}: {error}")))
    }

    pub(super) fn source(&self, file: &str) -> io::Result<String> {
        // The Mozilla and WebKit suites include legacy sources with invalid UTF-8.
        Ok(String::from_utf8_lossy(&self.read(file)?).into_owned())
    }
}

#[derive(Default)]
pub(super) struct Directives<'a> {
    pub(super) locale: String,
    pub(super) zone: &'a str,
    pub(super) files: Vec<&'a str>,
    pub(super) no_harness: bool,
    pub(super) gc: bool,
    pub(super) microtasks: bool,
    pub(super) bundle: bool,
    pub(super) throws: bool,
    pub(super) ignore_rejections: bool,
}

impl<'a> Directives<'a> {
    pub(super) fn parse(suite: Suite, file: &str, source: &'a str) -> Result<Self, String> {
        let mut directives = Self {
            locale: "en-US".into(),
            ..Self::default()
        };
        if suite == Suite::Mozilla {
            directives.gc = true;
            return Ok(directives);
        }
        let mut flag_locale = String::new();
        let (mut all, mut messages, mut lang) = ("", "", "");
        for line in source.lines() {
            let Some(comment) = line.trim().strip_prefix("//") else {
                continue;
            };
            let comment = comment.trim();
            let (key, value) = comment.split_once(':').unwrap_or((comment, ""));
            match key {
                "Flags" => {
                    for flag in value.split_whitespace() {
                        if let Some(locale) = flag.strip_prefix("--icu-locale=") {
                            flag_locale = locale.replace('_', "-");
                            continue;
                        }
                        let normalized = flag.replace('_', "-");
                        match normalized.as_str() {
                            "--ignore-unhandled-promises" => directives.ignore_rejections = true,
                            "--expose-gc" if suite != Suite::Intl => directives.gc = true,
                            "--throws" if suite == Suite::Mjsunit => directives.throws = true,
                            "--enable-queue-microtask" if suite == Suite::Mjsunit => {
                                directives.microtasks = true
                            }
                            "--allow-natives-syntax"
                                if suite == Suite::Mjsunit && ordinary_script(file) => {}
                            "--harmony-intl-best-fit-matcher"
                            | "--harmony-intl-locale-info-func"
                                if suite == Suite::Intl => {}
                            "--harmony" if suite != Suite::Intl => {}
                            "--bundle" if suite == Suite::Mjsunit => directives.bundle = true,
                            "--icu-timezone-data"
                            | "--harmony-shadow-realm"
                            | "--harmony-top-level-await"
                            | "--js-decorators"
                            | "--js-defer-import-eval"
                            | "--js-explicit-resource-management"
                            | "--js-immutable-arraybuffer"
                            | "--js-iterator-chunking"
                            | "--js-iterator-includes"
                            | "--js-iterator-join"
                            | "--js-iterator-sequencing"
                            | "--js-joint-iteration"
                            | "--js-nonextensible-applies-to-private"
                            | "--es-staging"
                            | "--js-staging"
                            | "--no-fuzzy-module-file-extensions"
                            | "--no-lazy"
                            | "--nolazy"
                                if suite == Suite::Mjsunit => {}
                            _ => return Err(format!("requires V8 flag {flag}")),
                        }
                    }
                }
                "Environment Variables" => {
                    for pair in value.split_whitespace() {
                        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
                        match name {
                            "LC_ALL" => all = value,
                            "LC_MESSAGES" => messages = value,
                            "LANG" => lang = value,
                            "TZ" => directives.zone = value,
                            _ => return Err(format!("requires environment setting {pair}")),
                        }
                    }
                }
                "Files" => directives.files.extend(value.split_whitespace()),
                "NO HARNESS" => directives.no_harness = true,
                _ => {}
            }
        }
        if !flag_locale.is_empty() {
            directives.locale = flag_locale;
        } else if let Some(locale) = [all, messages, lang]
            .into_iter()
            .find(|locale| !locale.is_empty())
        {
            directives.locale = locale.split('.').next().unwrap().replace('_', "-");
        }
        Ok(directives)
    }
}

// Ekuma's reviewed exceptions to --allow-natives-syntax at the shared pin.
fn ordinary_script(file: &str) -> bool {
    let file = file.strip_prefix("test/mjsunit/").unwrap_or(file);
    include_str!("mjsunit-ordinary.txt")
        .lines()
        .any(|path| path == file)
}

pub(super) fn mozilla_platform_skip(file: &str) -> bool {
    match file.strip_prefix("test/mozilla/data/").unwrap_or(file) {
        "js1_5/Regress/regress-360969-05.js" | "js1_5/Regress/regress-360969-06.js" => {
            cfg!(windows)
        }
        "js1_5/Regress/regress-280769-2.js" | "js1_5/Regress/regress-80981.js" => {
            cfg!(target_arch = "aarch64")
        }
        "ecma/Date/15.9.5.8.js"
        | "ecma/Date/15.9.5.10-2.js"
        | "ecma/Date/15.9.5.11-2.js"
        | "ecma/Date/15.9.5.12-2.js"
        | "ecma_3/RegExp/regress-311414.js"
        | "js1_5/Array/regress-99120-02.js"
        | "js1_5/extensions/regress-371636.js"
        | "js1_5/Regress/regress-203278-1.js"
        | "js1_5/Regress/regress-404755.js"
        | "js1_5/Regress/regress-451322.js" => cfg!(any(
            target_arch = "arm",
            target_arch = "aarch64",
            target_arch = "mips64"
        )),
        _ => false,
    }
}
