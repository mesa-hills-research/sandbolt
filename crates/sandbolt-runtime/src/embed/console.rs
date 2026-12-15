//! The `console` a host gives scripts through [`EngineBuilder::console`].
//!
//! [`EngineBuilder::console`]: super::EngineBuilder::console

use crate::api;
use crate::host::ChargedText;
use crate::root::{Args, Handle};
use crate::symbol::SymbolDescription;
use crate::value::ValueKind;

use super::{EngineError, JsError, JsResult, Scope};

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
    /// Returns the method name, for example `"warn"`.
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

/// Gives the engine `sink` and its default realm a global `console`. The
/// console is the engine's own, so its methods run as engine code, and only
/// the sink is a host call. The sink waits in this frame until nothing can
/// fail, so a console that can't be made leaves it with the host.
pub(crate) fn install(engine: &mut api::JsEngine, sink: ConsoleSink) -> Result<(), EngineError> {
    let mut sink = Some(sink);
    engine.scope_engine(|scope| {
        let console = scope.new_object()?;
        for level in LEVELS {
            let method = scope.new_engine_function(level.name(), 0, move |scope, call| {
                // The arguments convert first, since converting may run a
                // script's toString, which may log too.
                let line = line(scope, call.args)?;
                scope.host_call(|scope| {
                    if let Some(sink) = scope.engine_frame().runtime.adapters.console.as_mut() {
                        sink(level, line.text());
                    }
                })?;
                scope.undefined()
            })?;
            scope.define_method(console, level.name(), method)?;
        }
        scope.define_global("console", console)?;
        scope.engine_frame().runtime.adapters.console = sink.take();
        Ok(())
    })
}

/// The arguments as text, joined by spaces, in a buffer the heap is charged
/// for until it drops. Each converts as `String(value)` does, so a symbol
/// shows its description.
fn line<'s>(scope: &mut Scope<'s>, args: Args<'s>) -> JsResult<ChargedText> {
    #[cfg(any(test, feature = "internal"))]
    crate::panics::reach(crate::panics::PanicPoint::ConsoleLine);
    let mut line = ChargedText::default();
    for (index, arg) in args.iter().enumerate() {
        // Each argument counts toward a poll, also one that adds no text.
        scope.engine_frame().tick_interrupt(1).map_err(JsError)?;
        if index != 0 {
            line.push_str(scope.engine_frame(), " ").map_err(JsError)?;
        }
        text(scope, arg, &mut line).map_err(JsError)?;
    }
    Ok(line)
}

fn text<'s>(
    scope: &mut Scope<'s>,
    value: Handle<'s>,
    line: &mut ChargedText,
) -> crate::value::JsResult<()> {
    let ctx = scope.engine_frame();
    let ValueKind::Symbol(id) = ctx.get(value).decode() else {
        let string = crate::ops::convert::to_string(ctx, value)?;
        let ValueKind::String(id) = ctx.get(string).decode() else {
            unreachable!("ToString returns a string")
        };
        return line.push(ctx, id);
    };
    line.push_str(ctx, "Symbol(")?;
    match ctx.heap().symbols.get(id).map(|symbol| symbol.description) {
        Some(SymbolDescription::String(text)) => line.push(ctx, text)?,
        Some(SymbolDescription::WellKnown(known)) => line.push_str(ctx, known.description())?,
        Some(SymbolDescription::None) | None => {}
    }
    line.push_str(ctx, ")")
}
