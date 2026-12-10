//! The `console` a host gives scripts through [`EngineBuilder::console`].
//!
//! [`EngineBuilder::console`]: super::EngineBuilder::console

use crate::api;
use crate::root::{Args, Handle};
use crate::symbol::SymbolDescription;
use crate::value::ValueKind;

use super::{EngineError, JsResult, Scope};

/// Which `console` method a script called.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ConsoleLevel {
    /// `console.log`.
    Log,
    /// `console.info`.
    Info,
    /// `console.warn`.
    Warn,
    /// `console.error`.
    Error,
    /// `console.debug`.
    Debug,
}

impl ConsoleLevel {
    /// The method's name, such as `"warn"`.
    pub fn name(self) -> &'static str {
        match self {
            Self::Log => "log",
            Self::Info => "info",
            Self::Warn => "warn",
            Self::Error => "error",
            Self::Debug => "debug",
        }
    }
}

/// Where a script's console lines go.
pub(crate) type ConsoleSink = Box<dyn FnMut(ConsoleLevel, &str) + Send>;

const LEVELS: [ConsoleLevel; 5] = [
    ConsoleLevel::Log,
    ConsoleLevel::Info,
    ConsoleLevel::Warn,
    ConsoleLevel::Error,
    ConsoleLevel::Debug,
];

/// Gives the engine `sink` and its default realm a global `console`.
pub(crate) fn install(engine: &mut api::JsEngine, sink: ConsoleSink) -> Result<(), EngineError> {
    engine.scope_public(move |scope| {
        scope.0.runtime.adapters.console = Some(sink);
        let console = scope.new_object()?;
        for level in LEVELS {
            let method = scope.new_raw_function(level.name(), 0, move |scope, call| {
                // The arguments convert first, since converting may run a
                // script's toString, which may log too.
                let line = line(scope, call.args)?;
                if let Some(sink) = scope.0.runtime.adapters.console.as_mut() {
                    sink(level, &line);
                }
                scope.undefined()
            })?;
            scope.define_method(console, level.name(), method)?;
        }
        scope.define_global("console", console)
    })
}

/// The arguments as text, joined by spaces. Each converts as `String(value)`
/// does, so a symbol shows its description.
fn line<'s>(scope: &mut Scope<'s>, args: Args<'s>) -> JsResult<String> {
    let mut line = String::new();
    for (index, arg) in args.iter().enumerate() {
        if index != 0 {
            line.push(' ');
        }
        line.push_str(&text(scope, arg)?);
    }
    Ok(line)
}

fn text<'s>(scope: &mut Scope<'s>, value: Handle<'s>) -> JsResult<String> {
    let ValueKind::Symbol(id) = scope.0.get(value).decode() else {
        return scope.to_string(value);
    };
    let heap = scope.0.heap();
    let description = match heap.symbols.get(id).map(|symbol| symbol.description) {
        Some(SymbolDescription::String(text)) => crate::vm::exec::utf16_lossy(heap, text),
        Some(SymbolDescription::WellKnown(known)) => known.description().to_owned(),
        Some(SymbolDescription::None) | None => String::new(),
    };
    Ok(format!("Symbol({description})"))
}
