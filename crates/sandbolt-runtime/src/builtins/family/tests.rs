use super::*;
use crate::api::{EvalOptions, JsEngine};
use crate::atom::Atom;
use crate::builtins::define_data;
use crate::ops::property;
use crate::root::Args;
use crate::value::Abrupt;
use crate::{EngineError, EngineLimits};

// The family's global is a built-in atom, as Temporal's will be, so its name
// costs no string.
const GLOBAL: &str = "CallSite";

pub(super) static NAMESPACE: [Native; 2] = [
    Native::method("now", 0, arg_count),
    Native::getter("calendar", this_value),
];
pub(super) static DATE: [Native; 14] = [
    Native::constructor("PlainDate", 3, construct_date),
    Native::method("add", 1, arg_count),
    Native::method("subtract", 1, arg_count),
    Native::method("with", 1, arg_count),
    Native::method("withCalendar", 1, arg_count),
    Native::method("until", 1, arg_count),
    Native::method("since", 1, arg_count),
    Native::method("equals", 1, arg_count),
    Native::method("toPlainDateTime", 0, arg_count),
    Native::method("toZonedDateTime", 1, arg_count),
    Native::method("toString", 0, arg_count),
    Native::method("toJSON", 0, arg_count),
    Native::getter("year", this_value),
    Native::getter("month", this_value),
];
pub(super) static TIME: [Native; 10] = [
    Native::constructor("PlainTime", 0, construct_time),
    Native::method("add", 1, arg_count),
    Native::method("subtract", 1, arg_count),
    Native::method("with", 1, arg_count),
    Native::method("until", 1, arg_count),
    Native::method("round", 1, arg_count),
    Native::method("equals", 1, arg_count),
    Native::method("toString", 0, arg_count),
    Native::getter("hour", this_value),
    Native::getter("minute", this_value),
];
pub(super) static DURATION: [Native; 10] = [
    Native::constructor("Duration", 0, construct_duration),
    Native::method("negated", 0, arg_count),
    Native::method("abs", 0, arg_count),
    Native::method("add", 1, arg_count),
    Native::method("subtract", 1, arg_count),
    Native::method("round", 1, arg_count),
    Native::method("total", 1, arg_count),
    Native::method("toString", 0, arg_count),
    Native::getter("years", this_value),
    Native::getter("sign", this_value),
];
pub(super) static INSTANT: [Native; 9] = [
    Native::constructor("Instant", 1, construct_instant),
    Native::method("add", 1, arg_count),
    Native::method("subtract", 1, arg_count),
    Native::method("until", 1, arg_count),
    Native::method("since", 1, arg_count),
    Native::method("round", 1, arg_count),
    Native::method("equals", 1, arg_count),
    Native::method("toString", 0, arg_count),
    Native::getter("epochMilliseconds", this_value),
];
// Static methods, which give a constructor its own building shape.
pub(super) static INSTANT_STATICS: [Native; 2] = [
    Native::method("fromEpochMilliseconds", 1, arg_count),
    Native::method("compare", 2, arg_count),
];

fn arg_count<'s>(_: &mut ExecCtx<'_, 's>, _: Handle<'s>, args: Args<'s>) -> JsResult<Value> {
    Ok(Value::int32(args.len() as i32))
}

fn this_value<'s>(ctx: &mut ExecCtx<'_, 's>, this: Handle<'s>, _: Args<'s>) -> JsResult<Value> {
    Ok(ctx.get(this))
}

fn construct(ctx: &mut ExecCtx<'_, '_>, proto: Intrinsic) -> JsResult<Value> {
    let Some(new_target) = ctx.new_target() else {
        return Err(ctx.throw_type_error("constructor requires 'new'"));
    };
    let object =
        ctx.ordinary_create_from_intrinsic(new_target, proto, ObjectFlags::EXTENSIBLE, |_| {
            Ok(ObjectKind::Ordinary)
        })?;
    Ok(ctx.get(object))
}

fn construct_date<'s>(ctx: &mut ExecCtx<'_, 's>, _: Handle<'s>, _: Args<'s>) -> JsResult<Value> {
    construct(ctx, TS_DATE_PROTO)
}

fn construct_time<'s>(ctx: &mut ExecCtx<'_, 's>, _: Handle<'s>, _: Args<'s>) -> JsResult<Value> {
    construct(ctx, TS_TIME_PROTO)
}

fn construct_duration<'s>(
    ctx: &mut ExecCtx<'_, 's>,
    _: Handle<'s>,
    _: Args<'s>,
) -> JsResult<Value> {
    construct(ctx, TS_DURATION_PROTO)
}

fn construct_instant<'s>(ctx: &mut ExecCtx<'_, 's>, _: Handle<'s>, _: Args<'s>) -> JsResult<Value> {
    construct(ctx, TS_INSTANT_PROTO)
}

pub(super) fn create(ctx: &mut ExecCtx<'_, '_>) -> JsResult<()> {
    let namespace = new_namespace(ctx, TS_NAMESPACE)?;
    install_natives(ctx, namespace, &NAMESPACE)?;
    let namespace = ctx.get(namespace);
    let object_proto = ctx.realm().object_proto;
    let classes: [(&'static [Native], Intrinsic, Intrinsic); 4] = [
        (&DATE, TS_DATE, TS_DATE_PROTO),
        (&TIME, TS_TIME, TS_TIME_PROTO),
        (&DURATION, TS_DURATION, TS_DURATION_PROTO),
        (&INSTANT, TS_INSTANT, TS_INSTANT_PROTO),
    ];
    for (table, ctor, proto) in classes {
        ctx.with_scope(|ctx| {
            let namespace = ctx.root(namespace)?;
            let prototype = new_prototype(ctx, proto, Some(object_proto))?;
            let entry = &table[0];
            let id = native_id(table, 0);
            let length = u32::from(entry.length);
            let constructor = new_constructor(ctx, ctor, id, entry.name, length, Some(prototype))?;
            install_natives(ctx, prototype, table)?;
            if ctor == TS_INSTANT {
                install_natives(ctx, constructor, &INSTANT_STATICS)?;
            }
            let key = ctx.intern_str(entry.name)?;
            let flags = PropFlags::WRITABLE | PropFlags::CONFIGURABLE;
            define_data(ctx, namespace, key, constructor, flags)
        })?;
    }
    Ok(())
}

fn engine() -> JsEngine {
    JsEngine::new_with_test_families(EngineLimits::default()).unwrap()
}

fn eval(engine: &mut JsEngine, source: &str) -> String {
    engine
        .eval_to_string(source, EvalOptions::default())
        .unwrap_or_else(|error| panic!("{source}: {error:?}"))
}

fn slots(engine: &JsEngine) -> Vec<Value> {
    let realm = engine.default_realm();
    let lazy = &engine.runtime().heap().realm(realm).lazy;
    FAMILIES[usize::from(TS_NAMESPACE.family)]
        .slots()
        .map(|slot| lazy.get(slot).copied().unwrap_or(Value::UNDEFINED))
        .collect()
}

fn created(engine: &JsEngine) -> bool {
    let slots = slots(engine);
    let made = slots.iter().filter(|v| v.as_object().is_some()).count();
    assert!(made == 0 || made == slots.len(), "{slots:?}");
    made != 0
}

fn pending(engine: &mut JsEngine) -> bool {
    let realm = engine.default_realm();
    engine.runtime_mut().with_scope(realm, |ctx| {
        let global = ctx.realm().global_object;
        let key = ctx.intern_str(GLOBAL).unwrap();
        is_pending(ctx, global, key)
    })
}

struct Census {
    bytes: usize,
    objects: usize,
    shapes: usize,
    strings: usize,
    accessors: usize,
}

fn census(engine: &JsEngine) -> Census {
    let heap = engine.runtime().heap();
    Census {
        bytes: heap.ledger.used_bytes(),
        objects: heap.objects.len(),
        shapes: heap.shapes.len(),
        strings: heap.strings.len(),
        accessors: heap.accessors.len(),
    }
}

#[test]
fn a_family_adds_one_global_entry_to_a_new_engine() {
    let mut without = JsEngine::new(EngineLimits::default()).unwrap();
    let mut with = engine();
    for collect in [false, true] {
        if collect {
            without.collect_garbage();
            with.collect_garbage();
        }
        let (a, b) = (census(&without), census(&with));
        // One shape entry and one slot in globalThis's property table.
        assert_eq!(b.bytes, a.bytes + 16, "collected: {collect}");
        assert_eq!(b.objects, a.objects);
        assert_eq!(b.shapes, a.shapes);
        assert_eq!(b.strings, a.strings);
        assert_eq!(b.accessors, a.accessors);
    }
    assert!(!created(&with));
    let realm = with.default_realm();
    assert_eq!(with.runtime().heap().realm(realm).lazy.capacity(), 0);
}

#[test]
fn temporal_adds_one_property_at_bootstrap() {
    let mut without =
        JsEngine::new_with_test_builtins(EngineLimits::default(), false, true).unwrap();
    let mut with = JsEngine::new(EngineLimits::default()).unwrap();
    for collect in [false, true] {
        if collect {
            without.collect_garbage();
            with.collect_garbage();
        }
        let (a, b) = (census(&without), census(&with));
        assert_eq!(b.bytes, a.bytes + 16, "collected: {collect}");
        assert_eq!(b.objects, a.objects);
        assert_eq!(b.shapes, a.shapes);
        assert_eq!(b.strings, a.strings);
        assert_eq!(b.accessors, a.accessors);
    }
    let realm = with.default_realm();
    with.runtime_mut().with_scope(realm, |ctx| {
        assert_eq!(ctx.realm().lazy.capacity(), 0);
        assert!(is_pending(
            ctx,
            ctx.realm().global_object,
            Atom::get("Temporal")
        ));
    });
    assert_eq!(
        eval(
            &mut with,
            "Temporal.PlainMonthDay.from('--02-29').toString()"
        ),
        "02-29"
    );
    let realm = with.runtime().heap().realm(realm);
    for id in [TEMPORAL, PLAIN_YEAR_MONTH, PLAIN_MONTH_DAY] {
        assert!(realm.created(id).is_some());
    }
}

#[test]
fn plain_date_time_does_not_convert_directly_to_partial_dates() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let result = eval(
        &mut engine,
        "const p = Temporal.PlainDateTime.prototype;
         ['toPlainMonthDay' in p, 'toPlainYearMonth' in p].join('/')",
    );
    assert_eq!(result, "false/false");
}

#[test]
fn temporal_partial_dates_keep_references_and_convert_without_time() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let result = eval(
        &mut engine,
        "const { PlainDateTime, PlainMonthDay, PlainYearMonth } = Temporal;
         const show = { calendarName: 'always' };
         const ym = new PlainYearMonth(2024, 2, undefined, 29);
         const md = new PlainMonthDay(2, 29, undefined, 2000);
         const date = new PlainDateTime(2024, 2, 29, 23, 59).toPlainDate();
         [PlainYearMonth.from(ym).toString(show),
          PlainMonthDay.from(md).toString(show),
          date.toPlainYearMonth().toString(show),
          date.toPlainMonthDay().toString(show),
          ym.toPlainDate({ day: 31 }).toString(),
          md.toPlainDate({ year: 2023 }).toString(),
          md.with({ year: 1e20 }, { overflow: 'reject' }).toString()].join('/')",
    );
    assert_eq!(
        result,
        "2024-02-29[u-ca=iso8601]/2000-02-29[u-ca=iso8601]/2024-02-01[u-ca=iso8601]/\
         1972-02-29[u-ca=iso8601]/2024-02-29/2023-02-28/02-29"
    );
}

#[cfg(feature = "intl-calendars")]
#[test]
fn temporal_calendar_follows_the_date_across_time_zone_conversions() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let result = eval(
        &mut engine,
        "const date = Temporal.PlainDate.from({ calendar: 'japanese', era: 'heisei',
            eraYear: 1, monthCode: 'M01', day: 7 });
         const next = date.toZonedDateTime('UTC').add({ days: 1 });
         [date.era, date.eraYear, next.era, next.eraYear,
          next.toPlainDateTime().calendarId,
          next.toPlainDate().withCalendar('roc').year,
          date.toPlainYearMonth().toString()].join('/')",
    );
    assert_eq!(
        result,
        "showa/64/heisei/1/japanese/78/1989-01-01[u-ca=japanese]"
    );
}

#[test]
fn zoned_rounding_uses_the_first_start_of_each_day() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let result = eval(
        &mut engine,
        "const from = s => Temporal.ZonedDateTime.from(s + '[Antarctica/Casey]');
         const late = from('2010-03-04T23:10:00+08:00');
         const start = from('2010-03-04T00:00:00+11:00');
         const end = from('2010-03-05T00:00:00+11:00');
         const repeatedMidnight = from('2010-03-05T00:00:00+08:00');
         const round = roundingMode => late.round({ smallestUnit: 'day', roundingMode });
         [late.hoursInDay, late.startOfDay().equals(start),
          repeatedMidnight.startOfDay().equals(end),
          round('floor').equals(start), round('halfExpand').equals(end),
          round('ceil').equals(end)].join('/')",
    );
    assert_eq!(result, "24/true/true/true/true/true");
}

#[test]
fn year_month_rounding_checks_the_far_end_of_an_exact_difference() {
    let mut engine = JsEngine::new(EngineLimits::default()).unwrap();
    let result = eval(
        &mut engine,
        "const a = Temporal.PlainYearMonth.from('+275759-09');
         const b = Temporal.PlainYearMonth.from('+275760-09');
         try {
           a.until(b, { smallestUnit: 'year' });
           'returned';
         } catch (error) {
           a.until(b).toString() + '/' + error.name;
         }",
    );
    assert_eq!(result, "P1Y/RangeError");
}

#[test]
fn date_resolves_the_instant_intrinsic_only_when_called() {
    let mut engine = engine();
    let realm = engine.default_realm();
    assert_eq!(
        eval(&mut engine, "typeof Date.prototype.toTemporalInstant"),
        "function"
    );
    assert!(
        engine
            .runtime()
            .heap()
            .realm(realm)
            .created(TEMPORAL)
            .is_none()
    );
    assert_eq!(
        eval(
            &mut engine,
            "new Date(-1).toTemporalInstant().epochNanoseconds.toString()"
        ),
        "-1000000"
    );
    assert!(
        engine
            .runtime()
            .heap()
            .realm(realm)
            .created(INSTANT_PROTO)
            .is_some()
    );
}

#[test]
fn listing_global_names_creates_nothing() {
    let mut engine = engine();
    let listed = eval(
        &mut engine,
        "const names = Object.getOwnPropertyNames(globalThis);
         [names.indexOf('eval') < names.indexOf('CallSite'),
          Reflect.ownKeys(globalThis).includes('CallSite'),
          'CallSite' in globalThis, names.includes('Temporal'), names.includes('ShadowRealm')].join()",
    );
    assert_eq!(listed, "true,true,true,true,true");
    assert!(!created(&engine));
    assert!(pending(&mut engine));
    let realm = engine.default_realm();
    engine.runtime_mut().with_scope(realm, |ctx| {
        for name in ["Temporal", "ShadowRealm"] {
            assert!(is_pending(ctx, ctx.realm().global_object, Atom::get(name)));
        }
    });
}

#[test]
fn checking_a_global_s_attributes_creates_nothing() {
    let mut engine = engine();
    let checked = eval(
        &mut engine,
        "const seen = [];
         for (const key in globalThis) seen.push(key);
         const copy = Object.assign({}, globalThis);
         const spread = {...globalThis};
         const proxy = new Proxy(globalThis, {
           ownKeys: t => Reflect.ownKeys(t),
           has: () => true,
           deleteProperty: () => false,
         });
         [seen.includes('CallSite'), Object.keys(globalThis).includes('CallSite'),
          Object.values(globalThis).length === Object.keys(globalThis).length,
          'CallSite' in copy, 'CallSite' in spread,
          Object.hasOwn(globalThis, 'CallSite'), globalThis.hasOwnProperty('CallSite'),
          globalThis.propertyIsEnumerable('CallSite'), Object.isFrozen(globalThis),
          Reflect.ownKeys(proxy).includes('CallSite'), 'CallSite' in proxy,
          Reflect.deleteProperty(proxy, 'CallSite'),
          JSON.stringify(globalThis).includes('CallSite')].join()",
    );
    assert_eq!(
        checked,
        "false,false,true,false,false,true,true,false,false,true,true,false,false"
    );
    assert!(!created(&engine));
    // Declarations check the global's attributes before they replace it.
    eval(&mut engine, "var CallSite = 1; function F() {}");
    assert!(!created(&engine));
    assert_eq!(eval(&mut engine, "CallSite"), "1");
}

#[test]
fn the_first_read_creates_the_family_once() {
    let mut engine = engine();
    assert_eq!(eval(&mut engine, "typeof CallSite"), "object");
    assert!(created(&engine));
    assert!(!pending(&mut engine));
    let after_first = census(&engine);
    let checks = eval(
        &mut engine,
        "const T = CallSite;
         const date = new T.PlainDate();
         const desc = Object.getOwnPropertyDescriptor(T.PlainDate.prototype, 'year');
         [T === globalThis.CallSite,
          T.PlainDate.prototype.constructor === T.PlainDate,
          Object.getPrototypeOf(date) === T.PlainDate.prototype,
          date.add(1, 2), date.year === date, T.now(), T.calendar === T,
          T.PlainDate.name, T.PlainDate.length, T.PlainDate.prototype.add.name,
          desc.get.name, typeof desc.set, Object.getPrototypeOf(T.Instant) === Function.prototype,
          Object.getOwnPropertyNames(T.PlainDate).join('/'),
          Object.getOwnPropertyNames(T.Instant).join('/'), T.Instant.compare(1, 2),
          Object.getOwnPropertyNames(T).join('/')].join()",
    );
    assert_eq!(
        checks,
        "true,true,true,2,true,0,true,PlainDate,3,add,get year,undefined,true,\
         prototype/length/name,prototype/length/name/fromEpochMilliseconds/compare,2,\
         now/calendar/PlainDate/PlainTime/Duration/Instant"
    );
    let realm = engine.default_realm();
    let namespace = engine.runtime().heap().realm(realm).created(TS_NAMESPACE);
    assert_eq!(eval(&mut engine, "typeof CallSite.Duration"), "function");
    assert_eq!(
        engine.runtime().heap().realm(realm).created(TS_NAMESPACE),
        namespace
    );
    assert!(census(&engine).objects >= after_first.objects);
}

#[test]
fn a_descriptor_read_creates_the_family() {
    let mut engine = engine();
    let desc = eval(
        &mut engine,
        "const d = Object.getOwnPropertyDescriptor(globalThis, 'CallSite');
         [typeof d.value, d.value === CallSite, d.writable, d.enumerable, d.configurable].join()",
    );
    assert_eq!(desc, "object,true,true,false,true");
    assert!(created(&engine));
}

#[test]
fn a_global_changed_before_first_use_is_never_created() {
    for (source, expected, creates) in [
        ("delete CallSite; typeof CallSite", "undefined", false),
        (
            "CallSite = 1; CallSite + typeof globalThis.CallSite",
            "1number",
            false,
        ),
        (
            "Object.defineProperty(globalThis, 'CallSite', {value: 2, writable: false}); CallSite",
            "2",
            false,
        ),
        ("var CallSite; typeof CallSite", "object", true),
        // A store whose receiver differs from the target reads only the
        // receiver property's kind, never its value.
        (
            "Reflect.set({}, 'CallSite', 42, globalThis) + ',' + CallSite",
            "true,42",
            false,
        ),
        (
            "class B {}; class C extends B { m() { super.CallSite = 3; } };
             C.prototype.m.call(globalThis); CallSite",
            "3",
            false,
        ),
        (
            "Reflect.set({}, 'CallSite', 4, new Proxy(globalThis, {})) + ',' + CallSite",
            "true,4",
            true,
        ),
    ] {
        let mut engine = engine();
        assert_eq!(eval(&mut engine, source), expected, "{source}");
        assert_eq!(created(&engine), creates, "{source}");
    }
}

#[test]
fn installing_built_ins_again_keeps_a_fixed_global() {
    for (source, check, expected) in [
        (
            "Object.defineProperty(globalThis, 'CallSite', {value: 42, writable: false, configurable: false})",
            "CallSite",
            "42",
        ),
        // A global that takes no new names gets none back.
        (
            "delete CallSite; Object.preventExtensions(globalThis)",
            "typeof CallSite",
            "undefined",
        ),
        // A replaced, configurable global is defined again, as an eager one is.
        ("CallSite = 1", "typeof CallSite.Instant", "function"),
    ] {
        let mut engine = engine();
        eval(&mut engine, source);
        let realm = engine.default_realm();
        engine.runtime_mut().install_builtins(realm).unwrap();
        assert_eq!(eval(&mut engine, check), expected, "{source}");
    }
}

#[test]
fn an_internal_lookup_creates_the_family_after_its_global_is_gone() {
    let mut engine = engine();
    eval(&mut engine, "delete CallSite");
    let realm = engine.default_realm();
    let ok = engine.runtime_mut().with_scope(realm, |ctx| {
        let proto = ctx.intrinsic(TS_DATE_PROTO)?;
        let ctor = ctx.intrinsic(TS_DATE)?;
        let proto = ctx.root(Value::object(proto))?;
        let key = Atom::get("constructor");
        let back = property::get_property(ctx, proto, key)?;
        Ok::<_, Abrupt>(back == Value::object(ctor))
    });
    assert_eq!(ok, Ok(true));
    assert!(created(&engine));
    assert_eq!(eval(&mut engine, "typeof CallSite"), "undefined");
}

#[test]
fn another_realm_creates_its_own_family() {
    let mut engine = engine();
    let realm = engine.default_realm();
    let other = engine
        .runtime_mut()
        .with_scope(realm, |ctx| {
            let other = ctx.create_realm_with_builtins()?;
            let global = ctx.with_realm(other, |ctx| ctx.realm().global_object);
            let own = ctx.root(Value::object(ctx.realm().global_object))?;
            let global = ctx.root(Value::object(global))?;
            let key = ctx.intern_str("other")?;
            property::set_property(ctx, own, key, global)?;
            Ok::<_, Abrupt>(other)
        })
        .unwrap();
    let checks = eval(
        &mut engine,
        "const F = new other.Function();
         F.prototype = null;
         const T = other.CallSite;
         [T !== CallSite, T === other.CallSite,
          Object.getPrototypeOf(T.PlainDate) === other.Function.prototype,
          Object.getPrototypeOf(new T.PlainDate()) === T.PlainDate.prototype,
          Object.getPrototypeOf(Reflect.construct(T.PlainDate, [], Object)) === Object.prototype,
          Object.getPrototypeOf(Reflect.construct(CallSite.Instant, [], F))
            === other.CallSite.Instant.prototype].join()",
    );
    assert_eq!(checks, "true,true,true,true,true,true");
    let own = engine.runtime().heap().realm(realm).created(TS_NAMESPACE);
    let theirs = engine.runtime().heap().realm(other).created(TS_NAMESPACE);
    assert!(own.is_some() && theirs.is_some() && own != theirs);
}

#[test]
fn running_out_of_memory_while_creating_leaves_the_family_to_a_retry() {
    let mut fired_any = false;
    for k in 0.. {
        let mut engine = engine();
        engine.collect_garbage();
        let ledger = engine.runtime().heap().ledger.clone();
        ledger.fail_after(Some(k));
        let result = engine.eval_to_string(
            "CallSite.Duration.prototype.round.name",
            EvalOptions::default(),
        );
        let fired = !ledger.failpoint_armed();
        ledger.fail_after(None);
        if !fired {
            assert_eq!(result, Ok("round".into()));
            assert!(fired_any);
            assert!(k > 50, "creation took only {k} charges");
            return;
        }
        fired_any = true;
        assert!(
            matches!(result, Err(EngineError::OutOfMemory { .. })),
            "charge {k}"
        );
        let slots = slots(&engine);
        // A failure after the family is made, in the property reads that follow, keeps it.
        let made = created(&engine);
        assert!(
            made || slots.iter().all(|v| *v == Value::UNDEFINED),
            "{slots:?}"
        );
        // The retry runs on the heap the failure left, without a collection.
        let checks = eval(
            &mut engine,
            "const T = CallSite;
             [T === CallSite, T.Duration.prototype.constructor === T.Duration,
              T.Duration.prototype.round.name, new T.Instant().add(1),
              T.Instant.compare.name].join()",
        );
        assert_eq!(checks, "true,true,round,1,compare", "charge {k}");
    }
}

#[test]
fn creation_respects_the_heap_cap() {
    let mut engine = engine();
    let realm = engine.default_realm();
    let ledger = engine.runtime().heap().ledger.clone();
    let read = |engine: &mut JsEngine| {
        engine.runtime_mut().with_scope(realm, |ctx| {
            let global = ctx.root(Value::object(ctx.realm().global_object))?;
            let key = ctx.intern_str(GLOBAL)?;
            let oom = property::get_property(ctx, global, key).map_err(|_| ctx.is_oom());
            ctx.take_exception();
            Ok::<_, Abrupt>(oom)
        })
    };
    // Leave 1 KiB, less than the family needs.
    engine.collect_garbage();
    let spare = ledger.limit_bytes() - ledger.reserve_bytes() - ledger.used_bytes();
    let held = spare - 1024;
    ledger.charge_bytes(held).unwrap();
    assert_eq!(read(&mut engine), Ok(Err(true)));
    assert!(ledger.peak_bytes() <= ledger.limit_bytes());
    assert!(!created(&engine));
    assert!(pending(&mut engine));
    ledger.release_bytes(held);
    assert!(read(&mut engine).unwrap().is_ok());
    assert!(created(&engine));
}

#[test]
fn an_interrupt_stops_creation_before_it_starts() {
    let mut engine = engine();
    let realm = engine.default_realm();
    let read = |engine: &mut JsEngine| {
        engine.runtime_mut().with_scope(realm, |ctx| {
            let global = ctx.root(Value::object(ctx.realm().global_object))?;
            let key = ctx.intern_str(GLOBAL)?;
            property::get_property(ctx, global, key)
        })
    };
    engine.set_interrupt_handler(Some(Box::new(|| true)));
    assert_eq!(read(&mut engine), Err(Abrupt::Interrupted));
    assert!(!created(&engine));
    assert!(pending(&mut engine));
    engine.set_interrupt_handler(None);
    let value = read(&mut engine).unwrap();
    assert!(created(&engine));
    assert_eq!(
        value.as_object(),
        engine.runtime().heap().realm(realm).created(TS_NAMESPACE)
    );
}

#[test]
fn creation_asks_the_interrupt_handler_however_much_ran_before() {
    let mut engine = engine();
    let stop = crate::tests::Shared::new(false);
    let flag = stop.clone();
    engine.set_interrupt_handler(Some(Box::new(move || flag.get())));
    // The script's first poll leaves a full count of steps before the next.
    eval(&mut engine, "let i = 0; while (i < 10) i++;");
    stop.set(true);
    let realm = engine.default_realm();
    let read = engine.runtime_mut().with_scope(realm, |ctx| {
        let global = ctx.root(Value::object(ctx.realm().global_object))?;
        let key = ctx.intern_str(GLOBAL)?;
        property::get_property(ctx, global, key)
    });
    assert_eq!(read, Err(Abrupt::Interrupted));
    assert!(!created(&engine));
}

#[test]
fn a_compiled_image_reaches_the_family() {
    let mut engine = engine();
    let source = sandbolt_syntax::SourceText::from_utf8(
        "image.js",
        "globalThis.result = typeof new CallSite.PlainTime().round;",
    );
    let options = sandbolt_syntax::ParseOptions {
        goal: sandbolt_syntax::ParseGoal::Script,
        strict: false,
        annex_b: true,
        enclosing_private_names: &[],
        max_depth: 256,
        max_bytes: usize::MAX,
    };
    let image = sandbolt_compiler::compile_source(&source, options).unwrap();
    engine.execute_image(&image, None).unwrap();
    assert_eq!(eval(&mut engine, "result"), "function");
    assert!(created(&engine));
}

#[test]
fn each_native_of_every_table_has_its_own_id() {
    let mut seen = std::collections::HashSet::new();
    for family in FAMILIES {
        for table in family.natives {
            for index in 0..table.len() {
                let id = native_id(table, index);
                assert!((NATIVE_BASE..=NATIVE_LAST).contains(&id.0));
                assert!(seen.insert(id.0));
                assert!(std::ptr::fn_addr_eq(native(id).unwrap(), table[index].call));
            }
        }
    }
    let after = NativeFnId(NATIVE_BASE + seen.len() as u16);
    assert!(native(after).is_none());
}

/// Describes the object a global holds, its own properties three levels deep
/// with their flags, as a string to compare between engines.
fn describe(engine: &mut JsEngine, name: &str) -> String {
    let source = format!(
        "(() => {{
           const seen = [];
           const out = [];
           const walk = (o, path, depth) => {{
             if (o === null || (typeof o !== 'object' && typeof o !== 'function')) {{
               out.push(path + '=' + (typeof o === 'string' ? o : typeof o));
               return;
             }}
             const at = seen.indexOf(o);
             if (at >= 0) {{ out.push(path + '=#' + at); return; }}
             seen.push(o);
             if (depth > 2) {{ out.push(path + '=' + typeof o); return; }}
             const keys = Object.getOwnPropertyNames(o).concat(Object.getOwnPropertySymbols(o));
             for (const k of keys) {{
               const d = Object.getOwnPropertyDescriptor(o, k);
               const p = path + '.' + String(k) + '['
                 + (d.writable ? 'w' : '') + (d.enumerable ? 'e' : '') + (d.configurable ? 'c' : '') + ']';
               if ('value' in d) walk(d.value, p, depth + 1);
               else {{ walk(d.get, p + 'get', depth + 1); walk(d.set, p + 'set', depth + 1); }}
             }}
           }};
           walk(globalThis[{name:?}], {name:?}, 0);
           return out.join('\\n');
         }})()"
    );
    eval(engine, &source)
}

fn engine_with_module_source() -> JsEngine {
    let mut engine = engine();
    let realm = engine.default_realm();
    engine
        .runtime_mut()
        .with_scope(realm, |ctx| {
            let global = ctx.root(Value::object(ctx.realm().global_object))?;
            ctx.define_abstract_module_source(global)
        })
        .unwrap();
    engine
}

/// The globals of a new engine that hold a family not created yet.
fn lazy_globals() -> Vec<String> {
    let mut engine = engine_with_module_source();
    let realm = engine.default_realm();
    engine.runtime_mut().with_scope(realm, |ctx| {
        let global = ctx.realm().global_object;
        let heap = ctx.heap();
        let shape = heap.shape(heap.object(global).shape);
        let keys: Vec<_> = shape.live_props().map(|(_, prop)| prop.key).collect();
        keys.into_iter()
            .filter(|&key| is_pending(ctx, global, key))
            .map(|key| property::key_text(ctx.heap(), key))
            .collect()
    })
}

#[test]
fn every_family_survives_running_out_of_memory_while_it_is_created() {
    let names = lazy_globals();
    assert!(names.len() >= FAMILIES.len() - 1, "{names:?}");
    for name in names {
        let expected = describe(&mut engine_with_module_source(), &name);
        let mut fired_any = false;
        for k in 0.. {
            let mut engine = engine_with_module_source();
            let ledger = engine.runtime().heap().ledger.clone();
            ledger.fail_after(Some(k));
            let result = engine.eval_to_string(&format!("typeof {name}"), EvalOptions::default());
            let fired = !ledger.failpoint_armed();
            ledger.fail_after(None);
            if !fired {
                assert!(result.is_ok(), "{name}: {result:?}");
                assert!(fired_any, "{name}");
                break;
            }
            fired_any = true;
            assert!(
                matches!(result, Err(EngineError::OutOfMemory { .. })),
                "{name}, charge {k}"
            );
            // The retry runs on the heap the failure left, without a collection.
            assert_eq!(describe(&mut engine, &name), expected, "{name}, charge {k}");
        }
    }
}
