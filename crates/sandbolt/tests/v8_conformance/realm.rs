use std::sync::Arc;

use sandbolt_runtime::internal::api::eval_script;
use sandbolt_runtime::internal::object::ErrorKind;
use sandbolt_runtime::internal::ops::call;
use sandbolt_runtime::internal::ops::property::{self, PropertyDescriptor};
use sandbolt_runtime::internal::value::RealmId;
use sandbolt_runtime::internal::{ExecCtx, Handle, JsResult, Value, ValueKind};

use sandbolt::{Stored, Tracer};

use super::shell::{Host, options, state, string};

#[derive(Clone, Copy)]
struct Entry {
    realm: RealmId,
    domain: usize,
    denied_factory: Stored,
    reporter: Stored,
    detached: bool,
}

#[derive(Clone, Copy)]
struct DeniedView {
    owner: RealmId,
    requester: RealmId,
    object: Stored,
}

#[derive(Default)]
pub(super) struct Realms {
    entries: Vec<Option<Entry>>,
    denied_views: Vec<DeniedView>,
    next_domain: usize,
    active_callers: Vec<RealmId>,
    shared: Option<Stored>,
}

impl Realms {
    pub(super) fn trace(&self, tracer: &Tracer<'_>) {
        if let Some(shared) = self.shared {
            shared.trace(tracer);
        }
        for entry in self.entries.iter().flatten() {
            entry.denied_factory.trace(tracer);
            entry.reporter.trace(tracer);
        }
        for view in &self.denied_views {
            view.object.trace(tracer);
        }
    }

    fn index(&self, realm: RealmId) -> Option<usize> {
        self.entries
            .iter()
            .position(|entry| entry.is_some_and(|entry| entry.realm == realm))
    }

    fn entry(&self, i: usize) -> Option<Entry> {
        self.entries.get(i).copied().flatten()
    }

    fn fresh_domain(&mut self) -> usize {
        let domain = self.next_domain;
        self.next_domain += 1;
        domain
    }
}

pub(super) fn reporter<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    callback: Handle<'s>,
) -> JsResult<Handle<'s>> {
    let reporter = ctx.host_function_realm(callback).and_then(|realm| {
        let realms = &state(ctx).realms;
        realms
            .index(realm)
            .and_then(|index| realms.entry(index))
            .map(|entry| entry.reporter)
    });
    if let Some(reporter) = reporter {
        ctx.load(reporter)
    } else {
        ctx.root(Value::UNDEFINED)
    }
}

pub(super) fn can_access<'s>(ctx: &mut ExecCtx<'_, 's>, receiver: Handle<'s>) -> JsResult<bool> {
    let requester = caller(ctx).and_then(|index| state(ctx).realms.entry(index));
    let Some(requester) = requester.filter(|entry| !entry.detached) else {
        return Ok(false);
    };
    let value = ctx.get(receiver);
    if value.as_object().is_none() {
        return Ok(true);
    }
    for i in 0..state(ctx).realms.entries.len() {
        if let Some(entry) = state(ctx).realms.entry(i)
            && value == raw_global(ctx, entry)
        {
            return Ok(!entry.detached && entry.domain == requester.domain);
        }
    }
    for i in 0..state(ctx).realms.denied_views.len() {
        let view = state(ctx).realms.denied_views[i];
        let object = ctx.load(view.object)?;
        if value == ctx.get(object) {
            return Ok(false);
        }
    }
    Ok(true)
}

fn caller(ctx: &mut ExecCtx<'_, '_>) -> Option<usize> {
    let id = ctx.host_caller_realm();
    state(ctx).realms.index(id)
}

fn get<'s>(ctx: &mut ExecCtx<'_, 's>, object: Handle<'s>, key: &str) -> JsResult<Handle<'s>> {
    let key = ctx.intern_str(key)?;
    let value = property::get_property(ctx, object, key)?;
    ctx.root(value)
}

fn error(ctx: &mut ExecCtx<'_, '_>, text: &str) -> sandbolt_runtime::internal::Abrupt {
    ctx.throw_error(ErrorKind::Error, text)
}

fn select<'s>(ctx: &mut ExecCtx<'_, 's>, id: Option<Handle<'s>>) -> JsResult<(usize, Entry)> {
    let number = id
        .and_then(|id| ctx.get(id).as_number())
        .ok_or_else(|| error(ctx, "Invalid argument"))?;
    let index = (number.trunc().rem_euclid(4_294_967_296.0) as u32) as usize;
    let entry = state(ctx)
        .realms
        .entry(index)
        .ok_or_else(|| error(ctx, "Invalid realm index"))?;
    Ok((index, entry))
}

fn raw_global(ctx: &ExecCtx<'_, '_>, entry: Entry) -> Value {
    Value::object(ctx.heap().realm(entry.realm).global_object)
}

fn global<'s>(ctx: &mut ExecCtx<'_, 's>, entry: Entry) -> JsResult<Handle<'s>> {
    let id = ctx.realm_id();
    let requester = caller(ctx)
        .or_else(|| state(ctx).realms.index(id))
        .and_then(|caller| state(ctx).realms.entry(caller))
        .expect("Realm method has a shell realm");
    if !entry.detached && requester.domain == entry.domain {
        return ctx.root(raw_global(ctx, entry));
    }
    let existing = state(ctx)
        .realms
        .denied_views
        .iter()
        .find(|view| view.owner == entry.realm && view.requester == requester.realm)
        .copied();
    if let Some(view) = existing {
        return ctx.load(view.object);
    }
    // A denied access throws the requesting realm's TypeError.
    let factory = ctx.load(requester.denied_factory)?;
    let this = ctx.root(Value::UNDEFINED)?;
    let args = ctx.args(&[])?;
    let result = call::call(ctx, factory, this, args)?;
    let object = ctx.root(result)?;
    let stored = ctx.store(object);
    state(ctx).realms.denied_views.push(DeniedView {
        owner: entry.realm,
        requester: requester.realm,
        object: stored,
    });
    Ok(object)
}

// Forked realms get fresh intrinsics and shell objects. The domain controls
// access to the global view returned to a different realm.
fn create(ctx: &mut ExecCtx<'_, '_>, host: &Arc<Host>, domain: usize) -> JsResult<(usize, Entry)> {
    let realm = ctx.create_realm_with_builtins()?;
    let entry = ctx.with_realm(realm, |ctx| host.install_realm(ctx, domain));
    match entry {
        Ok(entry) => {
            let realms = &mut state(ctx).realms;
            let index = realms.entries.len();
            realms.entries.push(Some(entry));
            Ok((index, entry))
        }
        Err(abrupt) => {
            ctx.unroot_host_realm(realm);
            Err(abrupt)
        }
    }
}

pub(super) fn install_initial(ctx: &mut ExecCtx<'_, '_>, host: &Arc<Host>) -> JsResult<()> {
    let domain = state(ctx).realms.fresh_domain();
    let entry = host.install_realm(ctx, domain)?;
    state(ctx).realms.entries.push(Some(entry));
    Ok(())
}

impl Host {
    fn install_realm(
        self: &Arc<Self>,
        ctx: &mut ExecCtx<'_, '_>,
        domain: usize,
    ) -> JsResult<Entry> {
        let reporter = self.install_shell(ctx)?.expect("full shell reporter");
        install(ctx, self)?;
        let denied = eval_script(ctx, include_str!("realm.js"), options("v8-realm.js", false))?;
        let denied = ctx.root(denied)?;
        Ok(Entry {
            realm: ctx.realm_id(),
            domain,
            denied_factory: ctx.store(denied),
            reporter,
            detached: false,
        })
    }
}

fn install(ctx: &mut ExecCtx<'_, '_>, host: &Arc<Host>) -> JsResult<()> {
    let object = ctx.new_object()?;
    let h = host.clone();
    let create_closed = ctx.new_function("create", 0, move |ctx, call| {
        if let Some(arg) = call.args.get(0)
            && ctx.get(arg).as_object().is_some()
        {
            match get(ctx, arg, "create_own_microtask_queue") {
                Ok(value) if sandbolt_runtime::internal::ops::convert::to_boolean(ctx, value) => {
                    return Err(error(
                        ctx,
                        "Separate realm microtask queues are unsupported",
                    ));
                }
                Ok(_) => {}
                Err(sandbolt_runtime::internal::Abrupt::Thrown) => {
                    ctx.take_exception();
                }
                Err(abrupt) => return Err(abrupt),
            }
        }
        let domain = state(ctx).realms.fresh_domain();
        let (i, _) = create(ctx, &h, domain)?;
        ctx.root(Value::number(i as f64))
    })?;
    let h = host.clone();
    let create_open = ctx.new_function("createAllowCrossRealmAccess", 0, move |ctx, _| {
        let domain = caller(ctx)
            .and_then(|i| state(ctx).realms.entry(i))
            .map_or_else(|| state(ctx).realms.fresh_domain(), |entry| entry.domain);
        let (i, _) = create(ctx, &h, domain)?;
        ctx.root(Value::number(i as f64))
    })?;
    let evaluate = ctx.new_function("eval", 2, |ctx, call| {
        let (_, mut entry) = select(ctx, call.args.get(0))?;
        if let Some(options) = call.args.get(2)
            && ctx.get(options).as_object().is_some()
        {
            let kind = get(ctx, options, "type")?;
            if matches!(ctx.get(kind).decode(), ValueKind::String(_)) {
                let _ = get(ctx, options, "arguments")?;
            }
            (_, entry) = select(ctx, call.args.get(0))?;
            if !matches!(ctx.get(kind).decode(), ValueKind::String(_))
                || string(ctx, kind)? != "string"
            {
                return Err(error(ctx, "Invalid argument"));
            }
        }
        let source = call
            .args
            .get(1)
            .filter(|&source| matches!(ctx.get(source).decode(), ValueKind::String(_)))
            .ok_or_else(|| error(ctx, "Invalid argument"))?;
        let source = string(ctx, source)?;
        let caller = ctx.host_caller_realm();
        state(ctx).realms.active_callers.push(caller);
        let result = ctx.with_realm(entry.realm, |ctx| {
            eval_script(ctx, &source, options("(d8)", false))
        });
        state(ctx).realms.active_callers.pop();
        let result = result?;
        if result == raw_global(ctx, entry) {
            global(ctx, entry)
        } else {
            ctx.root(result)
        }
    })?;
    let global_fn = ctx.new_function("global", 1, |ctx, call| {
        let (_, entry) = select(ctx, call.args.get(0))?;
        global(ctx, entry)
    })?;
    let current = ctx.new_function("current", 0, |ctx, _| {
        let i = caller(ctx).map_or(Value::UNDEFINED, |index| Value::number(index as f64));
        ctx.root(i)
    })?;
    let owner = ctx.new_function("owner", 1, |ctx, call| {
        let value = call
            .args
            .get(0)
            .map(|v| ctx.get(v))
            .filter(|v| v.as_object().is_some())
            .ok_or_else(|| error(ctx, "Invalid argument"))?;
        let length = state(ctx).realms.entries.len();
        for i in 0..length {
            let Some(entry) = state(ctx).realms.entry(i) else {
                continue;
            };
            if !entry.detached && value == raw_global(ctx, entry) {
                return ctx.root(Value::number(i as f64));
            }
        }
        let views = state(ctx).realms.denied_views.len();
        for i in 0..views {
            let view = state(ctx).realms.denied_views[i];
            let object = ctx.load(view.object)?;
            if value == ctx.get(object)
                && let Some(index) = state(ctx).realms.index(view.owner)
                && state(ctx)
                    .realms
                    .entry(index)
                    .is_some_and(|entry| !entry.detached)
            {
                return ctx.root(Value::number(index as f64));
            }
        }
        ctx.root(Value::UNDEFINED)
    })?;
    let shared_get = ctx.new_function("get shared", 0, |ctx, _| {
        let shared = state(ctx).realms.shared;
        if let Some(shared) = shared {
            ctx.load(shared)
        } else {
            ctx.root(Value::UNDEFINED)
        }
    })?;
    let shared_set = ctx.new_function("set shared", 1, |ctx, call| {
        let shared = call.args.get(0).map(|value| ctx.store(value));
        state(ctx).realms.shared = shared;
        ctx.root(Value::UNDEFINED)
    })?;
    let key = ctx.intern_str("shared")?;
    property::define_own_property(
        ctx,
        object,
        key,
        PropertyDescriptor {
            get: Some(shared_get),
            set: Some(shared_set),
            enumerable: Some(true),
            configurable: Some(true),
            ..Default::default()
        },
    )?;
    for (name, function) in [
        ("create", create_closed),
        ("createAllowCrossRealmAccess", create_open),
        ("eval", evaluate),
        ("global", global_fn),
        ("current", current),
        ("owner", owner),
    ] {
        ctx.define(object, name, function)?;
    }
    for command in ["dispose", "detachGlobal", "navigate", "navigateSameOrigin"] {
        let h = host.clone();
        let method = ctx.new_function(command, 1, move |ctx, call| {
            let (i, entry) = select(ctx, call.args.get(0))?;
            if i == 0
                || Some(i) == caller(ctx)
                || entry.realm == ctx.realm_id()
                || state(ctx).realms.active_callers.contains(&entry.realm)
            {
                return Err(error(ctx, "Invalid realm index"));
            }
            if command == "detachGlobal" {
                state(ctx).realms.entries[i].as_mut().unwrap().detached = true;
            } else if command == "dispose" {
                state(ctx).realms.entries[i] = None;
                ctx.unroot_host_realm(entry.realm);
            } else {
                let domain = if command == "navigateSameOrigin" {
                    entry.domain
                } else {
                    state(ctx).realms.fresh_domain()
                };
                let realm = ctx.create_realm_with_builtins()?;
                let replacement = ctx.with_realm(realm, |ctx| h.install_realm(ctx, domain));
                match replacement {
                    Ok(replacement) => {
                        state(ctx).realms.entries[i] = Some(replacement);
                        ctx.unroot_host_realm(entry.realm);
                    }
                    Err(error) => {
                        ctx.unroot_host_realm(realm);
                        return Err(error);
                    }
                }
                return ctx.root(Value::number(i as f64));
            }
            ctx.root(Value::UNDEFINED)
        })?;
        ctx.define(object, command, method)?;
    }
    ctx.define_global("Realm", object)
}
