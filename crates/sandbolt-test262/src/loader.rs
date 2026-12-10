use std::fs;
use std::path::{Path, PathBuf};

use sandbolt_runtime::embed::{ModuleLoader, ModuleSource};

use crate::config::normalize;

pub(crate) struct Fixtures {
    root: PathBuf,
    entry: PathBuf,
    local: bool,
}

/// What a fixture module holds, before it becomes a [`ModuleSource`].
#[derive(Debug, PartialEq)]
enum Fixture {
    Js(String),
    Json(String),
    Text(String),
    Bytes(Vec<u8>),
    SourceObject,
}

const STD: &str = "export const gc = globalThis.gc; export const evalScript = $262.evalScript;";
const SOURCE_OBJECT: &str = "<module source>";

impl Fixtures {
    pub(crate) fn new(root: &Path, entry: &Path, local: bool) -> Self {
        Self {
            root: root.to_owned(),
            entry: entry.to_owned(),
            local,
        }
    }

    fn name(&self, path: &Path) -> String {
        path.strip_prefix(&self.root)
            .unwrap_or(path)
            .to_string_lossy()
            .replace(std::path::MAIN_SEPARATOR, "/")
    }

    /// The name of the file `specifier` refers to from `referrer`, relative
    /// to the root.
    fn name_of(&self, specifier: &str, referrer: &str) -> String {
        if (self.local && specifier == "qjs:std") || specifier == SOURCE_OBJECT {
            return specifier.into();
        }
        let referrer = if referrer.starts_with('<') {
            self.entry.clone()
        } else {
            self.root.join(referrer)
        };
        let base = if specifier.starts_with('.') || !specifier.contains('/') {
            referrer.parent().unwrap_or(&self.root)
        } else {
            &self.root
        };
        self.name(&normalize(&base.join(specifier)))
    }

    fn fixture(&self, name: &str, module_type: Option<&str>) -> Result<Fixture, String> {
        if module_type.is_none() {
            if self.local && name == "qjs:std" {
                return Ok(Fixture::Js(STD.into()));
            }
            if name == SOURCE_OBJECT {
                return Ok(Fixture::SourceObject);
            }
        }
        let kind = match module_type {
            None if name.ends_with(".json") => Some("json"),
            None => None,
            kind @ Some("json" | "text" | "bytes") => kind,
            Some(kind) => return Err(format!("unsupported module type: '{kind}'")),
        };
        let bytes = fs::read(self.root.join(name))
            .map_err(|_| format!("could not load module filename '{name}'"))?;
        match kind {
            Some("bytes") => Ok(Fixture::Bytes(bytes)),
            Some("text") => Ok(Fixture::Text(String::from_utf8_lossy(&bytes).into())),
            _ => {
                let source = String::from_utf8(bytes)
                    .map_err(|_| format!("invalid UTF-8 in module '{name}'"))?;
                if kind == Some("json") {
                    Ok(Fixture::Json(source))
                } else {
                    Ok(Fixture::Js(source))
                }
            }
        }
    }
}

impl ModuleLoader for Fixtures {
    fn resolve(&self, specifier: &str, referrer: &str) -> Result<String, String> {
        Ok(self.name_of(specifier, referrer))
    }

    fn load(&self, name: &str, module_type: Option<&str>) -> Result<ModuleSource, String> {
        Ok(match self.fixture(name, module_type)? {
            Fixture::Js(source) => ModuleSource::js(source),
            Fixture::Json(source) => ModuleSource::json(source),
            Fixture::Text(text) => ModuleSource::text(text),
            Fixture::Bytes(bytes) => ModuleSource::bytes(bytes),
            Fixture::SourceObject => ModuleSource::source_object("TestModuleSource"),
        })
    }
}

pub(crate) fn is_test(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.ends_with(".js") && !name.ends_with("_FIXTURE.js"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::Scratch;

    #[test]
    fn resolves_types_and_normalizes_identity() {
        let tree = Scratch::new();
        let entry = tree.write("s/main.js", "");
        tree.write("s/dep_FIXTURE.js", "export const x = 1;");
        tree.write("values.json", "{\"value\": 1}");
        tree.write("s/text_FIXTURE.txt", "hello\n");
        tree.write("s/bytes_FIXTURE.bytes", [0, 128, 255]);
        let loader = Fixtures::new(&tree.0, &entry, false);
        let name = |specifier| loader.name_of(specifier, "s/main.js");
        assert_eq!(name("./a/../dep_FIXTURE.js"), "s/dep_FIXTURE.js");
        assert_eq!(name("dep_FIXTURE.js"), "s/dep_FIXTURE.js");
        assert_eq!(name("../values.json"), "values.json");
        assert_eq!(loader.name_of("./main.js", "<eval>"), "s/main.js");
        assert_eq!(
            loader.fixture("s/dep_FIXTURE.js", None),
            Ok(Fixture::Js("export const x = 1;".into()))
        );
        assert_eq!(
            loader.fixture("values.json", None),
            Ok(Fixture::Json("{\"value\": 1}".into()))
        );
        assert_eq!(
            loader.fixture("values.json", Some("text")),
            Ok(Fixture::Text("{\"value\": 1}".into()))
        );
        assert_eq!(
            loader.fixture("s/text_FIXTURE.txt", Some("text")),
            Ok(Fixture::Text("hello\n".into()))
        );
        assert_eq!(
            loader.fixture("s/bytes_FIXTURE.bytes", Some("bytes")),
            Ok(Fixture::Bytes(vec![0, 128, 255]))
        );
        assert_eq!(
            loader.fixture(&name("./none.js"), None),
            Err("could not load module filename 's/none.js'".into())
        );
        assert_eq!(
            loader.fixture("s/none.js", Some("other")),
            Err("unsupported module type: 'other'".into())
        );
        assert_eq!(
            loader.fixture(&name(SOURCE_OBJECT), None),
            Ok(Fixture::SourceObject)
        );
        assert!(is_test(&entry));
        assert!(!is_test(Path::new("dep_FIXTURE.js")));
        assert!(!is_test(Path::new("file.json")));
    }
}
