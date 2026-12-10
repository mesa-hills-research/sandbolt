use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use sandbolt::{InterruptHandle, ModuleLoader, ModuleRequest, ResolvedModule, Stored, Tracer};
use sandbolt_runtime::internal::api::{EvalOptions, JsEngine, eval_script};
use sandbolt_runtime::internal::host::HostData;
use sandbolt_runtime::internal::object::ErrorKind;
use sandbolt_runtime::internal::ops::{call, convert, property};
use sandbolt_runtime::internal::{
    EngineError, EngineLimits, ExecCtx, Handle, JsResult, Value, ValueKind,
};

use super::{
    realm,
    suite::{Checkout, Directives, Suite},
};

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Outcome {
    Pass,
    Fail(String),
    Skip(String),
    Timeout,
    Broken(String),
}

impl Outcome {
    fn broken(error: impl fmt::Display) -> Self {
        Self::Broken(error.to_string())
    }
}

#[derive(Clone, Copy)]
enum Exit {
    Quit(i32),
    GcArguments,
    Termination,
}

#[derive(Clone, Copy)]
enum Stage {
    Evaluation,
    ScriptCheckpoint,
    Tasks,
}

pub(super) struct State {
    output: String,
    output_limit: usize,
    suppressed: bool,
    exit: Option<Exit>,
    scheduler: Option<Stored>,
    pub(super) realms: realm::Realms,
}

impl HostData for State {
    fn trace(&self, tracer: &Tracer<'_>) {
        if let Some(scheduler) = self.scheduler {
            scheduler.trace(tracer);
        }
        self.realms.trace(tracer);
    }
}

pub(super) fn state<'a>(ctx: &'a mut ExecCtx<'_, '_>) -> &'a mut State {
    ctx.state_mut().expect("V8 shell state")
}

pub(super) fn string<'s>(ctx: &mut ExecCtx<'_, 's>, value: Handle<'s>) -> JsResult<String> {
    let string = convert::to_string(ctx, value)?;
    let ValueKind::String(id) = ctx.get(string).decode() else {
        unreachable!()
    };
    Ok(char::decode_utf16(ctx.heap().string_units(id))
        .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect())
}

type BundleSources = BTreeMap<String, String>;
type BundleEntries<'a> = Vec<(String, &'a str, bool)>;

// d8 registers every module in a bundle before evaluating its entry scripts.
fn bundle<'a>(
    file: &str,
    source: &'a str,
) -> Result<Option<(BundleSources, BundleEntries<'a>)>, String> {
    const MARKER: &str = "// JS_BUNDLE_";
    let mut rest = source.trim_start();
    while !rest.starts_with(MARKER) {
        let comment = if let Some(text) = rest.strip_prefix("//") {
            text.split_once('\n')
        } else if let Some(text) = rest.strip_prefix("/*") {
            text.split_once("*/")
        } else {
            return Ok(None);
        };
        let Some((_, tail)) = comment else {
            return Ok(None);
        };
        rest = tail.trim_start();
    }
    let mut modules = BTreeMap::new();
    let mut entries = Vec::new();
    let mut anonymous = 0;
    for part in rest.split(MARKER).skip(1) {
        let (header, body) = part.split_once('\n').unwrap_or((part, ""));
        let body = body.split('\0').next().unwrap();
        let header = header.trim_end_matches('\r');
        if header == "SCRIPT" {
            entries.push((file.to_owned(), body, false));
            continue;
        }
        let entry = header.starts_with("MODULE_ENTRYPOINT");
        let name = if header == "MODULE_ENTRYPOINT" {
            let name = format!("entrypoint_{anonymous}.mjs");
            anonymous += 1;
            name
        } else if let Some(name) = header
            .strip_prefix("MODULE_ENTRYPOINT:")
            .or_else(|| header.strip_prefix("MODULE:"))
        {
            name.to_owned()
        } else {
            continue;
        };
        if modules.insert(name.clone(), body.to_owned()).is_some() {
            return Err(format!("duplicate bundle module {name}"));
        }
        if entry {
            entries.push((name, body, true));
        }
    }
    Ok(Some((modules, entries)))
}

struct Loader {
    checkout: Arc<Checkout>,
    modules: BundleSources,
}

impl ModuleLoader for Loader {
    fn resolve(&self, request: ModuleRequest<'_>) -> Result<ResolvedModule, String> {
        let specifier = request.specifier().split('\0').next().unwrap();
        let kind = request.module_type();
        let (name, bytes) = if let Some(src) = specifier.strip_prefix("data:text/javascript,") {
            if kind.is_none() && specifier.ends_with(".wasm") {
                return Err("d8 loads WebAssembly modules only in source phase imports".into());
            }
            (specifier.to_owned(), src.as_bytes().to_vec())
        } else {
            let referrer = request.referrer();
            let base = if referrer.starts_with("data:text/javascript,") {
                Path::new("")
            } else {
                Path::new(referrer).parent().unwrap_or(Path::new(""))
            };
            let specifier = specifier.replace('\\', "/");
            let file = if specifier.starts_with("https://") || specifier.starts_with("http://") {
                Path::new(&specifier).to_owned()
            } else {
                base.join(specifier)
            };
            let file = file.to_str().ok_or("Non-UTF-8 module path")?;
            let file = file.strip_prefix("./").unwrap_or(file);
            if let Some(source) = self.modules.get(file) {
                (file.to_owned(), source.as_bytes().to_vec())
            } else {
                let path = self.checkout.path(file).map_err(|e| e.to_string())?;
                let name = self
                    .checkout
                    .relative(&path)
                    .ok_or("Module is outside the checkout")?;
                (name, self.checkout.read(file).map_err(|e| e.to_string())?)
            }
        };
        let text = || String::from_utf8_lossy(&bytes).into_owned();
        match kind {
            None => Ok(ResolvedModule::Source {
                name,
                source: text(),
            }),
            Some("json") => Ok(ResolvedModule::Json {
                name,
                source: text(),
            }),
            Some("text") => Ok(ResolvedModule::Text { name, text: text() }),
            Some("bytes") => Ok(ResolvedModule::Bytes { name, bytes }),
            Some(kind) => Err(format!("Unsupported module type {kind}")),
        }
    }
}

pub(super) struct Host {
    root: Arc<Checkout>,
    interrupt: InterruptHandle,
    termination_requested: Arc<AtomicBool>,
    full: bool,
    gc: bool,
    microtasks: bool,
}

impl Host {
    pub(super) fn install_shell(&self, ctx: &mut ExecCtx<'_, '_>) -> JsResult<Option<Stored>> {
        let interrupt = self.interrupt.clone();
        let stop = interrupt.clone();
        let read = self.root.clone();
        let exists = self.root.clone();
        let readbuffer = self.root.clone();
        let os_name = match std::env::consts::OS {
            name @ ("linux" | "macos" | "windows" | "android") => name,
            _ => "unknown",
        };
        let path = std::env::args_os().next().unwrap_or_default();
        let write = ctx.new_function("write", 1, |ctx, args| {
            let value = string(ctx, args.args.get(0).unwrap())?;
            let state = state(ctx);
            let remaining = state.output_limit - state.output.len();
            let mut end = remaining.min(value.len());
            while !value.is_char_boundary(end) {
                end -= 1;
            }
            state.output.push_str(&value[..end]);
            state.suppressed |= value.len() > remaining;
            ctx.root(Value::UNDEFINED)
        })?;
        let execute = ctx.new_function("load", 1, move |ctx, call| {
            for arg in call.args.iter() {
                let name = string(ctx, arg)?;
                let source = read.source(&name).map_err(|_| {
                    ctx.throw_error(ErrorKind::Error, &format!("Error loading file: {name}"))
                })?;
                // d8.load always uses the classic script parse goal.
                eval_script(ctx, &source, options(&name, false))?;
            }
            ctx.root(Value::UNDEFINED)
        })?;
        let exists = ctx.new_function("exists", 1, move |ctx, call| {
            let arg = call
                .args
                .get(0)
                .ok_or_else(|| ctx.throw_error(ErrorKind::Error, "exists() takes one argument"))?;
            let name = string(ctx, arg)?;
            let name = name.split('\0').next().unwrap();
            let found = !name.is_empty() && exists.path(name).is_ok_and(|p| p.exists());
            ctx.root(Value::bool(found))
        })?;
        let read_bytes = ctx.new_function("readBytes", 1, move |ctx, call| {
            let name = string(
                ctx,
                call.args.get(0).expect("readbuffer passes a file name"),
            )?;
            let name = name.split('\0').next().unwrap();
            let bytes = readbuffer.read(name).map_err(|_| {
                ctx.throw_error(ErrorKind::Error, &format!("Error reading file: {name}"))
            })?;
            let units: Vec<_> = bytes.into_iter().map(u16::from).collect();
            ctx.new_utf16(&units)
        })?;
        let quit = ctx.new_function("exit", 1, move |ctx, call| {
            let code = ctx.get(call.args.get(0).unwrap()).as_number().unwrap() as i32;
            state(ctx).exit = Some(Exit::Quit(code));
            stop.interrupt();
            ctx.check_interrupt()?;
            unreachable!()
        })?;
        let requested = self.termination_requested.clone();
        let terminate = ctx.new_function("terminate", 0, move |ctx, _| {
            state(ctx).exit = Some(Exit::Termination);
            // An interrupt handle stops execution as the host call returns.
            // A deferred request instead waits for the VM's next poll.
            requested.store(true, Ordering::Relaxed);
            ctx.poll_interrupt_after_host_return();
            ctx.root(Value::UNDEFINED)
        })?;
        let stop = interrupt.clone();
        let terminate_now = ctx.new_function("terminateNow", 0, move |ctx, _| {
            state(ctx).exit = Some(Exit::Termination);
            stop.interrupt();
            ctx.check_interrupt()?;
            unreachable!()
        })?;
        let reporter = ctx.new_function("findExceptionReporter", 1, |ctx, call| {
            let callback = call
                .args
                .get(0)
                .expect("queueMicrotask passes the callback");
            realm::reporter(ctx, callback)
        })?;
        let access = ctx.new_function("canAccessReceiver", 1, |ctx, call| {
            let receiver = call.args.get(0).expect("version passes the receiver");
            let allowed = realm::can_access(ctx, receiver)?;
            ctx.root(Value::bool(allowed))
        })?;
        let full = ctx.root(Value::bool(self.full))?;
        let microtasks = ctx.root(Value::bool(self.microtasks))?;
        let os_name = ctx.new_string(os_name)?;
        let path = ctx.new_string(&path.to_string_lossy())?;
        let scheduler = if let Some(scheduler) = state(ctx).scheduler {
            ctx.load(scheduler)?
        } else {
            ctx.root(Value::UNDEFINED)?
        };
        for (name, value) in [
            ("__v8_write", write),
            ("__v8_execute", execute),
            ("__v8_exists", exists),
            ("__v8_read_bytes", read_bytes),
            ("__v8_exit", quit),
            ("__v8_terminate", terminate),
            ("__v8_terminate_now", terminate_now),
            ("__v8_full_shell", full),
            ("__v8_find_reporter", reporter),
            ("__v8_access", access),
            ("__v8_microtasks", microtasks),
            ("__v8_os", os_name),
            ("__v8_path", path),
            ("__v8_scheduler", scheduler),
        ] {
            ctx.define_global(name, value)?;
        }
        if self.gc {
            let gc = ctx.new_function("gc", 0, move |ctx, call| {
                if let Some(options) = call.args.get(0) {
                    // d8 reads these options before deciding which collection to run.
                    if ctx.get(options).as_object().is_some() {
                        let key = ctx.intern_str("type")?;
                        let kind = property::get_property(ctx, options, key)?;
                        let kind = ctx.root(kind)?;
                        for name in ["execution", "flavor"] {
                            let key = ctx.intern_str(name)?;
                            property::get_property(ctx, options, key)?;
                        }
                        if matches!(ctx.get(kind).decode(), ValueKind::String(_))
                            && string(ctx, kind)? == "major-snapshot"
                        {
                            let key = ctx.intern_str("filename")?;
                            property::get_property(ctx, options, key)?;
                        }
                    }
                    state(ctx).exit = Some(Exit::GcArguments);
                    interrupt.interrupt();
                    ctx.check_interrupt()?;
                }
                ctx.collect();
                ctx.root(Value::UNDEFINED)
            })?;
            ctx.define_global("gc", gc)?;
        }
        let shell = eval_script(ctx, include_str!("shell.js"), options("v8-shell.js", false))?;
        let reporter = if self.full {
            let shell = ctx.root(shell)?;
            if state(ctx).scheduler.is_none() {
                let key = ctx.intern_str("queue")?;
                let scheduler = property::get_property(ctx, shell, key)?;
                let scheduler = ctx.root(scheduler)?;
                state(ctx).scheduler = Some(ctx.store(scheduler));
            }
            let key = ctx.intern_str("reportException")?;
            let reporter = property::get_property(ctx, shell, key)?;
            let reporter = ctx.root(reporter)?;
            Some(ctx.store(reporter))
        } else {
            None
        };
        eval_script(
            ctx,
            "delete globalThis.__v8_write; delete globalThis.__v8_execute; delete globalThis.__v8_exists; delete globalThis.__v8_read_bytes; delete globalThis.__v8_exit; delete globalThis.__v8_terminate; delete globalThis.__v8_terminate_now; delete globalThis.__v8_full_shell; delete globalThis.__v8_find_reporter; delete globalThis.__v8_access; delete globalThis.__v8_microtasks; delete globalThis.__v8_os; delete globalThis.__v8_path; delete globalThis.__v8_scheduler;",
            options("v8-shell.js", false),
        )?;
        Ok(reporter)
    }
}

struct Shell {
    engine: JsEngine,
    deadline: Instant,
    stage: Stage,
    task_error: Option<EngineError>,
}

impl Shell {
    fn new(
        root: &Arc<Checkout>,
        suite: Suite,
        directives: &Directives<'_>,
        file: &str,
        timeout: Duration,
        modules: BundleSources,
    ) -> Result<Self, EngineError> {
        let mut engine = JsEngine::new(limits(file))?;
        let deadline = Instant::now() + timeout;
        let termination_requested = Arc::new(AtomicBool::new(false));
        let requested = termination_requested.clone();
        engine.set_interrupt_handler(Some(Box::new(move || {
            requested.load(Ordering::Relaxed) || Instant::now() >= deadline
        })));
        engine.set_module_loader(Arc::new(Loader {
            checkout: root.clone(),
            modules,
        }));
        if !directives.ignore_rejections {
            engine.track_promise_rejections();
        }
        let (zone, clock) = mozilla_environment(file);
        let zone = if directives.zone.is_empty() {
            zone
        } else {
            directives.zone
        };
        engine
            .set_locale(&directives.locale)
            .map_err(|e| EngineError::Failed(e.to_string()))?;
        engine
            .set_time_zone(zone)
            .map_err(|e| EngineError::Failed(e.to_string()))?;
        engine.set_state(State {
            output: String::new(),
            output_limit: if suite == Suite::WebKit || suite == Suite::Mozilla {
                1024 * 1024
            } else {
                2048
            },
            suppressed: false,
            exit: None,
            scheduler: None,
            realms: realm::Realms::default(),
        });
        let host = Arc::new(Host {
            root: root.clone(),
            interrupt: engine.interrupt_handle(),
            termination_requested,
            full: suite != Suite::Intl,
            gc: directives.gc,
            microtasks: directives.microtasks,
        });
        engine.scope(|ctx| {
            if host.full {
                realm::install_initial(ctx, &host)
            } else {
                host.install_shell(ctx).map(|_| ())
            }
        })?;
        let mut shell = Self {
            engine,
            deadline,
            stage: Stage::Evaluation,
            task_error: None,
        };
        if let Some(clock) = clock {
            shell.script("v8-clock.js", &format!(
                "globalThis.Date = (() => {{ const Date = globalThis.Date; const fixed = {clock}; \
                 Date.now = () => fixed; return new Proxy(Date, {{ apply() {{ return new Date(fixed).toString(); }}, \
                 construct(target, args, newTarget) {{ return Reflect.construct(target, args.length ? args : [fixed], newTarget); }} }}); }})();"
            ), false)?;
        }
        Ok(shell)
    }

    fn script(&mut self, name: &str, source: &str, module: bool) -> Result<(), EngineError> {
        self.stage = Stage::Evaluation;
        self.engine.eval(source, options(name, module))?;
        if module {
            self.pump_tasks()?;
            if self.engine.has_pending_module_evaluations() {
                return Err(EngineError::Failed(
                    "module evaluation is still pending".into(),
                ));
            }
        } else {
            self.stage = Stage::ScriptCheckpoint;
            self.engine.run_jobs()?;
        }
        Ok(())
    }

    fn scheduler_call(&mut self, method: &str) -> Result<bool, EngineError> {
        self.engine.scope(|ctx| {
            let Some(scheduler) = state(ctx).scheduler else {
                return Ok(false);
            };
            let scheduler = ctx.load(scheduler)?;
            let key = ctx.intern_str(method)?;
            let tick = property::get_property(ctx, scheduler, key)?;
            let tick = ctx.root(tick)?;
            let args = ctx.args(&[])?;
            let result = call::call(ctx, tick, scheduler, args)?;
            Ok(result == Value::bool(true))
        })
    }

    fn drain(&mut self) -> Result<(), EngineError> {
        self.pump_tasks()?;
        self.engine.check_unhandled_rejections()
    }

    fn pump_tasks(&mut self) -> Result<(), EngineError> {
        self.stage = Stage::Tasks;
        loop {
            self.engine.run_jobs()?;
            let ran_task = match self.scheduler_call("nextTask") {
                Ok(ran) => ran,
                Err(error @ (EngineError::Thrown(_) | EngineError::StackOverflow { .. })) => {
                    self.task_error.get_or_insert(error);
                    true
                }
                Err(error) => return Err(error),
            };
            if !ran_task {
                if !self.engine.has_pending_async_deadlines() {
                    return self.task_error.take().map_or(Ok(()), Err);
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }

    fn output(&mut self) -> (String, bool, Option<Exit>) {
        // Exit requests and timeouts leave the engine stopped until this host entry.
        self.engine.clear_interrupt();
        self.engine.set_interrupt_handler(None);
        self.engine
            .scope(|ctx| {
                let state = state(ctx);
                Ok((
                    std::mem::take(&mut state.output),
                    state.suppressed,
                    state.exit,
                ))
            })
            .expect("read V8 shell output")
    }
}

fn limits(file: &str) -> EngineLimits {
    let mut limits = EngineLimits::default();
    match file {
        // The generator constructor receives 65,526 arguments.
        "test/mjsunit/regress/regress-11491.js" => limits.stack_bytes = 8 << 20,
        // The long switch contains 64,000 increments compiled by eval.
        "test/mozilla/data/ecma_3/Statements/regress-444979.js" => limits.heap_bytes = 128 << 20,
        // Eval compiles assignments to 65,536 distinct global names.
        "test/mozilla/data/js1_5/Regress/regress-321971.js" => limits.heap_bytes = 128 << 20,
        // Eval compiles 32,768 regexp literals and the same number of strings.
        "test/mozilla/data/js1_5/Regress/regress-367561-03.js" => limits.heap_bytes = 256 << 20,
        // A million-element array and 100,000 nested arrays stay live for GC.
        "test/mozilla/data/js1_5/GC/regress-203278-2.js"
        // The array retains 600,000 objects at once.
        | "test/mozilla/data/js1_5/GC/regress-278725.js"
        // Eval compiles and retains 65,534 independent string literals.
        | "test/mozilla/data/js1_5/Regress/regress-159334.js"
        // A million linked objects stay live for GC.
        | "test/mozilla/data/js1_5/Regress/regress-203278-1.js"
        // Eval keeps 131,072 local or global function declarations alive.
        | "test/mozilla/data/js1_5/Regress/regress-360969-05.js"
        | "test/mozilla/data/js1_5/Regress/regress-360969-06.js"
        // The generated function contains 32,768 regexps and as many strings.
        | "test/mozilla/data/js1_5/Regress/regress-367561-01.js"
        // Object and array chains each have 250,000 levels at collection.
        | "test/webkit/fast/js/nested-object-gc.js" => limits.heap_bytes = 512 << 20,
        // 2n ** 1000000000n is a BigInt of about 125 MB, and storing it counts
        // a second copy of its limbs for a moment.
        "test/mjsunit/harmony/bigint/regressions.js" => limits.heap_bytes = 256 << 20,
        _ => {}
    }
    limits
}

pub(super) fn options(name: &str, module: bool) -> EvalOptions {
    EvalOptions {
        filename: name.into(),
        module,
        ..Default::default()
    }
}

// The Mozilla shell assumes US daylight saving rules for these clock samples.
fn mozilla_environment(file: &str) -> (&'static str, Option<i64>) {
    match file.strip_prefix("test/mozilla/data/ecma/Date/") {
        Some(
            "15.9.2.1.js" | "15.9.2.2-1.js" | "15.9.2.2-2.js" | "15.9.2.2-3.js" | "15.9.2.2-4.js"
            | "15.9.2.2-5.js" | "15.9.2.2-6.js",
        ) => ("UTC", Some(-5_364_662_400_000)),
        Some("15.9.5.8.js" | "15.9.5.14.js" | "15.9.5.34-1.js") => {
            ("America/Los_Angeles", Some(1_721_086_200_000))
        }
        Some("15.9.5.28-1.js" | "15.9.5.29-1.js" | "15.9.5.35-1.js") => {
            ("America/Los_Angeles", None)
        }
        _ => ("UTC", None),
    }
}

pub(super) fn run(root: &Arc<Checkout>, suite: Suite, file: &str, timeout: Duration) -> Outcome {
    let source = match root.source(file) {
        Ok(source) => source,
        Err(error) => return Outcome::broken(error),
    };
    let directives = match Directives::parse(suite, file, &source) {
        Ok(directives) => directives,
        Err(reason) => return Outcome::Skip(reason),
    };
    let timeout = if file == "test/webkit/dfg-int-overflow-in-loop.js" {
        timeout * 12
    } else {
        timeout
    };
    let bundled = if directives.bundle {
        match bundle(file, &source) {
            Ok(bundle) => bundle,
            Err(error) => return Outcome::Fail(error),
        }
    } else {
        None
    };
    let (modules, entries) = bundled.map_or((BundleSources::new(), None), |(modules, entries)| {
        (modules, Some(entries))
    });
    let mut shell = match Shell::new(root, suite, &directives, file, timeout, modules) {
        Ok(shell) => shell,
        Err(error) => return Outcome::broken(error),
    };
    let mut files = if directives.no_harness {
        Vec::new()
    } else {
        match suite.helpers(root, file) {
            Ok(files) => files,
            Err(error) => return Outcome::broken(error),
        }
    };
    files.extend(directives.files.iter().map(|file| (*file).to_owned()));
    if suite == Suite::WebKit {
        files.push("test/webkit/resources/standalone-pre.js".into());
    }
    files.push(file.to_owned());
    if suite == Suite::WebKit {
        files.push("test/webkit/resources/standalone-post.js".into());
    }
    let mut result = Ok(());
    let mut helper_failed = false;
    for name in files {
        result = if name == file {
            if let Some(entries) = &entries {
                entries
                    .iter()
                    .try_for_each(|(name, src, module)| shell.script(name, src, *module))
            } else {
                shell.script(file, &source, file.ends_with(".mjs"))
            }
        } else {
            let input = match root.source(&name) {
                Ok(input) => input,
                Err(error) => return Outcome::broken(error),
            };
            shell.script(&name, &input, name.ends_with(".mjs"))
        };
        if result.is_err() {
            helper_failed = name != file;
            break;
        }
    }
    if result.is_ok() {
        result = shell.drain();
    }
    let timed_out = Instant::now() >= shell.deadline;
    let (stdout, suppressed, exit) = shell.output();
    if matches!(exit, Some(Exit::GcArguments)) {
        return Outcome::Skip("requires V8 gc with arguments".into());
    }
    let negative_mozilla = suite == Suite::Mozilla && file.ends_with("-n.js");
    if let Some(Exit::Quit(code)) = exit {
        if directives.throws {
            return if code != 0 {
                Outcome::Pass
            } else {
                Outcome::Fail("expected a failing exit, but quit(0) succeeded".into())
            };
        }
        if code != 0 {
            return if negative_mozilla {
                Outcome::Pass
            } else {
                Outcome::Fail(format!("quit({code})"))
            };
        }
        if suite == Suite::Mjsunit {
            return Outcome::Pass;
        }
        // A successful exit still has stdout to check in Mozilla and WebKit.
        result = Ok(());
    } else if matches!(result, Err(EngineError::Interrupted { .. })) {
        if timed_out || !matches!(exit, Some(Exit::Termination)) {
            return Outcome::Timeout;
        }
        match shell.stage {
            Stage::Evaluation => result = Ok(()),
            Stage::ScriptCheckpoint => {
                return Outcome::Fail(
                    "d8 terminated during the script's microtask checkpoint".into(),
                );
            }
            Stage::Tasks => {
                if let Some(error) = shell.task_error.take() {
                    return Outcome::Fail(reason(error, file));
                }
                // d8 can keep processing tasks after termination. Stopping here
                // would miss any assertions in those tasks.
                match shell.scheduler_call("hasTasks") {
                    Ok(false) => result = Ok(()),
                    Ok(true) => {
                        return Outcome::Fail("d8 terminated with pending foreground tasks".into());
                    }
                    Err(error) => return Outcome::broken(error),
                }
            }
        }
        // Report rejections already recorded without running the cancelled jobs
        // or invoking JavaScript to format a thrown value.
        if shell.engine.has_unhandled_rejections() {
            return Outcome::Fail("unhandled promise rejection before d8 termination".into());
        }
    } else if helper_failed {
        return Outcome::broken(reason(result.unwrap_err(), file));
    }
    let expect_throw = directives.throws || negative_mozilla;
    if let Err(error) = result {
        // An uncaught overflow is the RangeError a d8 test expects.
        let thrown = matches!(
            error,
            EngineError::Thrown(_) | EngineError::StackOverflow { .. }
        );
        return if expect_throw && thrown {
            Outcome::Pass
        } else {
            Outcome::Fail(reason(error, file))
        };
    }
    if suppressed && matches!(suite, Suite::Mozilla | Suite::WebKit) {
        return Outcome::Fail("test exceeds the output limit".into());
    }
    if suite == Suite::Mozilla
        && let Some(index) = stdout.find("FAILED!")
    {
        return if expect_throw {
            Outcome::Pass
        } else {
            Outcome::Fail(stdout[index..].lines().next().unwrap().into())
        };
    }
    if expect_throw {
        return Outcome::Fail("expected an exception, but the test completed".into());
    }
    if suite == Suite::WebKit {
        let expected = format!("{}-expected.txt", file.rsplit_once('.').unwrap().0);
        return match root.source(&expected) {
            Ok(expected) => compare_webkit(&expected, &stdout),
            Err(error) => Outcome::broken(error),
        };
    }
    Outcome::Pass
}

fn reason(error: EngineError, file: &str) -> String {
    let location = match &error {
        EngineError::Thrown(exception) => exception.frames.iter().find(|frame| frame.file == file),
        _ => None,
    };
    match location {
        Some(frame) => format!(
            "{} (line {})",
            error
                .to_string()
                .lines()
                .next()
                .unwrap_or("JavaScript exception"),
            frame.line
        ),
        None => error.to_string(),
    }
}

// Match WebKit's expected output after removing comments and shell diagnostics.
fn compare_webkit(expected: &str, actual: &str) -> Outcome {
    fn trim(line: &str) -> &str {
        line.trim_matches(|c: char| c.is_whitespace() || ('\x1c'..='\x1f').contains(&c))
    }
    let want = expected
        .split(['\r', '\n'])
        .map(trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'));
    let got = actual
        .split([
            '\n', '\r', '\x0b', '\x0c', '\x1c', '\x1d', '\x1e', '\u{0085}', '\u{2028}', '\u{2029}',
        ])
        .map(trim)
        .filter(|line| {
            !line.is_empty()
                && ![
                    "==",
                    "**",
                    "ANDROID",
                    "###",
                    "WARNING: linker:",
                    "V8 is running with",
                    "Warning: unknown flag",
                ]
                .iter()
                .any(|prefix| line.starts_with(prefix))
                && *line != "Try --help for options"
        });
    let mut want = want.fuse();
    let mut got = got.fuse();
    for line in 1.. {
        let (want, got) = (want.next(), got.next());
        if want != got {
            return Outcome::Fail(format!("stdout line {line}, got {got:?}, want {want:?}"));
        }
        if want.is_none() {
            return Outcome::Pass;
        }
    }
    unreachable!()
}
