//! Generates JavaScript programs from fuzzer bytes.
//!
//! The input is split at every `0xFF` byte, and each piece becomes one
//! top-level statement, so a mutation inside a piece changes only that
//! statement. The program starts from a fixed prelude that declares one
//! variable of each kind the generator knows (array, typed array, buffer,
//! string, map, regexp, proxy, promise, Intl formatter, Temporal value and
//! more). Each statement calls methods on those variables with adversarial
//! arguments, mutates them from callbacks that run in the middle of a
//! native operation, builds deep structures, or evaluates generated text,
//! and may declare a new variable whose kind later statements know.
//!
//! Every statement sits in its own `try`, so a thrown error ends only that
//! statement. The output always parses. Text that might not, such as
//! regular expression patterns and `eval` source, is built at run time and
//! goes through `RegExp`, `eval` or `Function`.
//!
//! The grammar is a set of templates. A `$` followed by a letter in a
//! template is a slot that the generator fills (see [`Gen::slot`]).

use arbitrary::{Arbitrary, Unstructured};

/// The byte that separates statements in the input.
pub const SEPARATOR: u8 = 0xFF;
/// Statements past this many are ignored.
pub const MAX_STATEMENTS: usize = 32;
/// Once a program is this long, slots take their simplest forms.
const SOFT_SIZE: usize = 24 << 10;
/// How deep slots may nest before they take their simplest forms.
const MAX_DEPTH: u32 = 4;

/// Turns fuzzer bytes into a program.
pub fn program(data: &[u8]) -> String {
    let mut generator = Gen::new();
    for piece in data.split(|&byte| byte == SEPARATOR).take(MAX_STATEMENTS) {
        if piece.is_empty() {
            continue;
        }
        generator.u = Unstructured::new(piece);
        generator.top_statement();
    }
    generator.out
}

/// What a variable was last given. Scripts reassign variables from
/// callbacks, so this is what a variable most likely holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ty {
    Num,
    Big,
    Str,
    Sym,
    Arr,
    Typed,
    Buf,
    Shared,
    View,
    Obj,
    Func,
    Map,
    Set,
    Weak,
    Re,
    Proxy,
    Prom,
    Date,
    Iter,
    Err,
    NumFmt,
    DateFmt,
    Collator,
    Segmenter,
    Plain,
    Duration,
    Instant,
    Zoned,
    Class,
}

const ALL_TYPES: [Ty; 29] = [
    Ty::Num,
    Ty::Big,
    Ty::Str,
    Ty::Sym,
    Ty::Arr,
    Ty::Typed,
    Ty::Buf,
    Ty::Shared,
    Ty::View,
    Ty::Obj,
    Ty::Func,
    Ty::Map,
    Ty::Set,
    Ty::Weak,
    Ty::Re,
    Ty::Proxy,
    Ty::Prom,
    Ty::Date,
    Ty::Iter,
    Ty::Err,
    Ty::NumFmt,
    Ty::DateFmt,
    Ty::Collator,
    Ty::Segmenter,
    Ty::Plain,
    Ty::Duration,
    Ty::Instant,
    Ty::Zoned,
    Ty::Class,
];

/// The fixed start of every program, one variable per line.
const PRELUDE: [(Ty, &str); 30] = [
    (Ty::Arr, "[1, 2, 3, 4, 5, 6, 7, 8]"),
    (Ty::Arr, "[1.5, -0, 'x', {}, , NaN, 7]"),
    (Ty::Typed, "new Uint8Array([1, 2, 3, 4, 5, 6, 7, 8])"),
    (Ty::Buf, "new ArrayBuffer(16, {maxByteLength: 64})"),
    (Ty::Typed, "new Float64Array(v3)"),
    (Ty::View, "new DataView(v3)"),
    (Ty::Str, "'abc\\uD800def'"),
    (Ty::Obj, "{a: 1, b: 'x', 0: 2, length: 3}"),
    (Ty::Func, "function f(a, b) { return a + b; }"),
    (Ty::Map, "new Map([[1, 2], ['k', {}]])"),
    (Ty::Set, "new Set([1, 'a', 2.5])"),
    (Ty::Re, "/(a+)|(?<n>b)/g"),
    (Ty::Proxy, "new Proxy({x: 1}, {})"),
    (Ty::Prom, "Promise.resolve(7)"),
    (Ty::Date, "new Date(0)"),
    (Ty::Big, "12345678901234567890n"),
    (Ty::Sym, "Symbol('s')"),
    (Ty::Num, "1.5"),
    (Ty::Err, "new Error('e', {cause: v0})"),
    (Ty::Iter, "[1, 2, 3].values()"),
    (Ty::Typed, "new Int32Array(new SharedArrayBuffer(16))"),
    (Ty::Weak, "new WeakMap()"),
    (Ty::NumFmt, "new Intl.NumberFormat('en')"),
    (Ty::DateFmt, "new Intl.DateTimeFormat('en', {timeZone: 'UTC'})"),
    (Ty::Plain, "Temporal.PlainDate.from('2020-02-29')"),
    (Ty::Duration, "Temporal.Duration.from('P1Y2M3DT4H5M6.007S')"),
    (Ty::Class, "new (class extends Array {})(1, 2, 3)"),
    (Ty::Collator, "new Intl.Collator('de')"),
    (Ty::Segmenter, "new Intl.Segmenter('en', {granularity: 'word'})"),
    (Ty::Zoned, "Temporal.ZonedDateTime.from('2020-03-08T01:30-08:00[America/Los_Angeles]')"),
];

/// Templates for one kind of value.
struct Kind {
    /// Expressions that make a new value of the kind.
    make: &'static [&'static str],
    /// Expressions that use a value of the kind, `$v`. Those that start
    /// with `=` give a value of the same kind.
    uses: &'static [&'static str],
    /// Statements that change `$v` in place or give it a new value.
    changes: &'static [&'static str],
    /// The prototype that holds the methods in `uses`, for calling them
    /// on values of other kinds.
    proto: &'static str,
}

fn kind(ty: Ty) -> &'static Kind {
    match ty {
        Ty::Num => &NUM,
        Ty::Big => &BIG,
        Ty::Str => &STR,
        Ty::Sym => &SYM,
        Ty::Arr => &ARR,
        Ty::Typed => &TYPED,
        Ty::Buf => &BUF,
        Ty::Shared => &SHARED,
        Ty::View => &VIEW,
        Ty::Obj => &OBJ,
        Ty::Func => &FUNC,
        Ty::Map => &MAP,
        Ty::Set => &SET,
        Ty::Weak => &WEAK,
        Ty::Re => &RE,
        Ty::Proxy => &PROXY,
        Ty::Prom => &PROM,
        Ty::Date => &DATE,
        Ty::Iter => &ITER,
        Ty::Err => &ERR,
        Ty::NumFmt => &NUM_FMT,
        Ty::DateFmt => &DATE_FMT,
        Ty::Collator => &COLLATOR,
        Ty::Segmenter => &SEGMENTER,
        Ty::Plain => &PLAIN,
        Ty::Duration => &DURATION,
        Ty::Instant => &INSTANT,
        Ty::Zoned => &ZONED,
        Ty::Class => &CLASS,
    }
}

// Slots:
//   $v the variable a use or change applies to
//   $a any value          $n a number           $i a small integer
//   $N a count, often large, for deep or long structures
//   $s a string           $b a bigint           $t a boolean
//   $k a property key     $l an iterable or array-like
//   $o an object, often an options bag with getters
//   $d a property descriptor
//   $f a callback that changes a variable before it returns
//   $c a comparator       $H a proxy handler
//   $m a statement that changes a variable or a builtin
//   $e a nested statement
//   $p a regular expression pattern, as a string
//   $g regular expression flags
//   $E source text for eval or Function
//   $L a locale           $T a typed array constructor
//   $A an array   $F a function   $O an object   $B an array buffer
//   $S a set or set-like  $R a regexp  $P a promise or thenable
//   $W a typed array      $I an Int32Array      $X a Temporal-like value
//   $D a duration-like value
//   $w a fresh name, the same throughout one template

const NUM: Kind = Kind {
    make: &[
        "$n",
        "Number($a)",
        "parseFloat($s)",
        "Math.max($n, $n)",
        "$a - 0",
        "Math.f16round($n)",
        "Number.parseInt($s, $n)",
    ],
    uses: &[
        "$v.toFixed($n)",
        "$v.toPrecision($n)",
        "$v.toExponential($n)",
        "$v.toString($n)",
        "$v.toLocaleString($L, $o)",
        "$v + $a",
        "$v ** $n",
    ],
    changes: &["$v = $n", "$v++", "$v = -$v"],
    proto: "Number.prototype",
};

const BIG: Kind = Kind {
    make: &[
        "$b",
        "BigInt($n)",
        "BigInt.asIntN($n, $b)",
        "BigInt.asUintN($n, $b)",
        "BigInt($s)",
        "$b * $b",
        "$b ** $b",
        "$b << $b",
    ],
    uses: &[
        "$v.toString($n)",
        "$v.toLocaleString($L, $o)",
        "$v.valueOf()",
        "=$v * $v",
        "=$v / $b",
        "=$v >> $b",
        "$v + $a",
        "$v == $a",
        "$v < $a",
    ],
    changes: &["$v = $v * $v", "$v = -$v", "$v = $b"],
    proto: "BigInt.prototype",
};

const STR: Kind = Kind {
    make: &[
        "$s",
        "String($a)",
        "$s + $s",
        "`${$a}${$s}`",
        "String.fromCharCode($n, $n)",
        "String.fromCodePoint($n)",
        "String.raw({raw: $l}, $a, $a)",
        "$s.repeat($n)",
        "[$a, $a].join($s)",
        "JSON.stringify($a)",
        "$s.padEnd($N, $s)",
    ],
    uses: &[
        "$v.at($n)",
        "$v.charAt($n)",
        "$v.charCodeAt($n)",
        "$v.codePointAt($n)",
        "=$v.concat($a, $a)",
        "$v.endsWith($s, $n)",
        "$v.includes($s, $n)",
        "$v.indexOf($s, $n)",
        "$v.isWellFormed()",
        "$v.lastIndexOf($s, $n)",
        "$v.localeCompare($s, $L, $o)",
        "$v.match($R)",
        "[...$v.matchAll($R)]",
        "=$v.normalize($s)",
        "=$v.padEnd($n, $s)",
        "=$v.padStart($n, $s)",
        "=$v.repeat($n)",
        "=$v.replace($R, $f)",
        "=$v.replace($s, $s)",
        "=$v.replaceAll($R, $f)",
        "=$v.replaceAll($s, $f)",
        "$v.search($R)",
        "=$v.slice($n, $n)",
        "$v.split($R, $n)",
        "$v.split($s)",
        "$v.startsWith($s, $n)",
        "=$v.substring($n, $n)",
        "=$v.substr($n, $n)",
        "=$v.toLocaleLowerCase($L)",
        "=$v.toLocaleUpperCase($L)",
        "=$v.toLowerCase()",
        "=$v.toUpperCase()",
        "=$v.toWellFormed()",
        "=$v.trim()",
        "=$v.trimEnd()",
        "$v.anchor($s)",
        "[...$v]",
        "$v[$n]",
    ],
    changes: &["$v = $s", "$v += $s", "$v = $v.repeat(2)", "$v = $v.slice(1)"],
    proto: "String.prototype",
};

const SYM: Kind = Kind {
    make: &[
        "Symbol($s)",
        "Symbol.for($s)",
        "Symbol.iterator",
        "Symbol.asyncIterator",
        "Symbol.toPrimitive",
    ],
    uses: &[
        "$v.toString()",
        "$v.description",
        "Symbol.keyFor($v)",
        "Object($v)",
        "({[$v]: $a})",
    ],
    changes: &["$v = Symbol($s)"],
    proto: "Symbol.prototype",
};

const ARR: Kind = Kind {
    make: &[
        "[$a, $a, $a]",
        "[1, 2, 3, 4, 5, 6, 7, 8]",
        "[1.5, , 'x', {}, -0]",
        "new Array($n)",
        "Array.from($l, $f)",
        "Array.of($a, $a)",
        "Array.from({length: $n}, $f)",
        "new Array($n).fill($a)",
        "[...$s]",
        "Object.keys($a)",
        "$s.split($s)",
        "Array.prototype.concat.call($a, $l)",
        "[...$l]",
    ],
    uses: &[
        "$v.at($n)",
        "=$v.concat($a, $l)",
        "$v.copyWithin($n, $n, $n)",
        "$v.entries().next()",
        "$v.every($f)",
        "$v.fill($a, $n, $n)",
        "=$v.filter($f)",
        "$v.find($f)",
        "$v.findIndex($f)",
        "$v.findLast($f)",
        "$v.findLastIndex($f)",
        "=$v.flat($n)",
        "=$v.flatMap($f)",
        "$v.forEach($f)",
        "$v.includes($a, $n)",
        "$v.indexOf($a, $n)",
        "$v.join($s)",
        "$v.lastIndexOf($a, $n)",
        "=$v.map($f)",
        "$v.pop()",
        "$v.push($a, $a)",
        "$v.reduce($f, $a)",
        "$v.reduceRight($f, $a)",
        "$v.reverse()",
        "$v.shift()",
        "=$v.slice($n, $n)",
        "$v.some($f)",
        "$v.sort($c)",
        "=$v.splice($n, $n, $a, $a)",
        "$v.toLocaleString($L, $o)",
        "=$v.toReversed()",
        "=$v.toSorted($c)",
        "=$v.toSpliced($n, $n, $a)",
        "$v.toString()",
        "$v.unshift($a, $a)",
        "=$v.with($n, $a)",
        "$v.keys().toArray()",
        "$v[$n]",
        "$v.length = $n",
    ],
    changes: &[
        "$v.length = 0",
        "$v.length = $n",
        "$v.pop()",
        "$v.shift()",
        "$v.splice(0, $n)",
        "for (let i = 0; i < $N; i++) $v.push(i)",
        "$v.fill($a)",
        "Object.freeze($v)",
        "Object.setPrototypeOf($v, $a)",
        "$v[$n] = $a",
        "delete $v[$i]",
        "Object.defineProperty($v, $i, $d)",
        "$v.sort()",
        "$v.unshift($a)",
        "$v = $A",
    ],
    proto: "Array.prototype",
};

const TYPED: Kind = Kind {
    make: &[
        "new $T($n)",
        "new $T([1, 2, 3, 4, 5, 6, 7, 8])",
        "new $T($B)",
        "new $T($B, $n)",
        "new $T($B, $n, $n)",
        "new $T($l)",
        "$T.from($l, $f)",
        "$T.of($n, $n, $n)",
        "new $T(new ArrayBuffer($i * 8, {maxByteLength: 256}))",
        "new $T(new SharedArrayBuffer(64))",
        "new $T($W)",
        "Uint8Array.fromBase64($s, $o)",
        "Uint8Array.fromHex($s)",
    ],
    uses: &[
        "$v.at($n)",
        "$v.copyWithin($n, $n, $n)",
        "$v.entries().next()",
        "$v.every($f)",
        "$v.fill($a, $n, $n)",
        "=$v.filter($f)",
        "$v.find($f)",
        "$v.findIndex($f)",
        "$v.findLast($f)",
        "$v.findLastIndex($f)",
        "$v.forEach($f)",
        "$v.includes($a, $n)",
        "$v.indexOf($a, $n)",
        "$v.join($s)",
        "$v.lastIndexOf($a, $n)",
        "=$v.map($f)",
        "$v.reduce($f, $a)",
        "$v.reduceRight($f, $a)",
        "$v.reverse()",
        "$v.set($l, $n)",
        "$v.set($W, $n)",
        "=$v.slice($n, $n)",
        "$v.some($f)",
        "$v.sort($c)",
        "=$v.subarray($n, $n)",
        "$v.toLocaleString($L, $o)",
        "=$v.toReversed()",
        "=$v.toSorted($c)",
        "$v.toString()",
        "=$v.with($n, $a)",
        "$v.toBase64($o)",
        "$v.toHex()",
        "$v.setFromBase64($s, $o)",
        "$v.setFromHex($s)",
        "$v[$n] = $a",
        "$v.length",
        "Atomics.add($v, $n, $a)",
        "Atomics.compareExchange($v, $n, $a, $a)",
        "Atomics.store($v, $n, $a)",
        "Atomics.notify($v, $n, $n)",
        "Atomics.wait($v, $n, $a, 0)",
        "Atomics.waitAsync($v, $n, $a, $n)",
    ],
    changes: &[
        "$v.buffer.resize($n)",
        "$v.buffer.resize(0)",
        "$v.buffer.transfer($n)",
        "$v.buffer.transferToFixedLength()",
        "$v.fill($a)",
        "$v.set($l, $n)",
        "$v[$n] = $a",
        "structuredClone($v.buffer, {transfer: [$v.buffer]})",
        "Object.setPrototypeOf($v, $a)",
        "$v = $W",
    ],
    proto: "Object.getPrototypeOf(Int8Array.prototype)",
};

const BUF: Kind = Kind {
    make: &[
        "new ArrayBuffer($n)",
        "new ArrayBuffer($n, {maxByteLength: $n})",
        "new ArrayBuffer(16, {maxByteLength: 64})",
        "new ArrayBuffer($i, $o)",
        "$B.slice($n, $n)",
        "$B.transfer($n)",
        "$W.buffer",
    ],
    uses: &[
        "=$v.slice($n, $n)",
        "$v.resize($n)",
        "=$v.transfer($n)",
        "=$v.transferToFixedLength($n)",
        "$v.byteLength",
        "$v.maxByteLength",
        "$v.detached",
        "new $T($v, $n)",
        "new DataView($v, $n, $n)",
    ],
    changes: &[
        "$v.resize($n)",
        "$v.resize(0)",
        "$v.transfer()",
        "$v.transferToFixedLength()",
        "$v = $B",
    ],
    proto: "ArrayBuffer.prototype",
};

const SHARED: Kind = Kind {
    make: &[
        "new SharedArrayBuffer($n)",
        "new SharedArrayBuffer($n, {maxByteLength: $n})",
        "new SharedArrayBuffer(8, {maxByteLength: 64})",
    ],
    uses: &[
        "=$v.slice($n, $n)",
        "$v.grow($n)",
        "new $T($v, $n)",
        "new Int32Array($v)",
    ],
    changes: &["$v.grow($n)", "$v = new SharedArrayBuffer($n)"],
    proto: "SharedArrayBuffer.prototype",
};

const VIEW: Kind = Kind {
    make: &[
        "new DataView($B)",
        "new DataView($B, $n)",
        "new DataView($B, $n, $n)",
    ],
    uses: &[
        "$v.getInt8($n)",
        "$v.getUint16($n, $t)",
        "$v.getInt32($n, $t)",
        "$v.getFloat16($n, $t)",
        "$v.getFloat32($n, $t)",
        "$v.getFloat64($n, $t)",
        "$v.getBigInt64($n, $t)",
        "$v.setInt8($n, $a)",
        "$v.setUint16($n, $a, $t)",
        "$v.setInt32($n, $a, $t)",
        "$v.setFloat16($n, $a, $t)",
        "$v.setFloat64($n, $a, $t)",
        "$v.setBigUint64($n, $a, $t)",
        "$v.byteLength",
        "$v.byteOffset",
    ],
    changes: &[
        "$v.buffer.resize($n)",
        "$v.buffer.transfer()",
        "$v = new DataView($B)",
    ],
    proto: "DataView.prototype",
};

const OBJ: Kind = Kind {
    make: &[
        "{}",
        "{a: 1, b: 'x', 0: $a, length: $n}",
        "$o",
        "Object.create($a)",
        "Object.create(null)",
        "Object.fromEntries($l)",
        "Object.assign({}, $a, $a)",
        "{__proto__: $a, x: $a}",
        "{...$a}",
        "(function () { return arguments; })($a, $a)",
        "new Object($a)",
        "Object.groupBy($l, $f)",
        "Object($s)",
    ],
    uses: &[
        "$v.hasOwnProperty($k)",
        "$v.propertyIsEnumerable($k)",
        "$v.isPrototypeOf($a)",
        "$v.toString()",
        "$v.toLocaleString()",
        "$v.valueOf()",
        "$v.__lookupGetter__($k)",
        "$v.__defineGetter__($k, $f)",
        "$v[$k]",
        "$v[$k] = $a",
        "Object.keys($v)",
        "Object.entries($v)",
        "JSON.stringify($v)",
        "$k in $v",
    ],
    changes: &[
        "delete $v[$k]",
        "$v[$k] = $a",
        "Object.freeze($v)",
        "Object.seal($v)",
        "Object.preventExtensions($v)",
        "Object.setPrototypeOf($v, $a)",
        "Object.defineProperty($v, $k, $d)",
        "for (let i = 0; i < $N; i++) $v['p' + i] = i",
        "$v.__proto__ = $a",
        "$v = $O",
    ],
    proto: "Object.prototype",
};

const FUNC: Kind = Kind {
    make: &[
        "function (a, b) { $m; return a; }",
        "(a, b) => a + b",
        "async function (a) { $m; await a; $m; return a; }",
        "function* (a) { yield a; $m; yield $a; }",
        "async function* (a) { yield a; $m; }",
        "$F.bind($a, $a)",
        "class { constructor(a) { $m; this.x = a; } }",
        "Math.max",
        "Array.prototype.push",
        "Reflect.apply",
        "Function.prototype.call.bind($F)",
        "new Function('a', 'b', $E)",
        "Function.prototype",
        "eval",
    ],
    uses: &[
        "$v.call($a, $a, $a)",
        "$v.apply($a, $l)",
        "=$v.bind($a, $a)",
        "$v.toString()",
        "$v.length",
        "$v.name",
        "$v[Symbol.hasInstance]($a)",
        "$v($a, $a)",
        "new $v($a, $a)",
        "$v(...$l)",
        "Reflect.construct($v, $l, $F)",
        "$a instanceof $v",
    ],
    changes: &[
        "$v.prototype = $a",
        "Object.defineProperty($v, 'length', {value: $n})",
        "Object.defineProperty($v, 'name', {value: $a})",
        "Object.defineProperty($v, 'prototype', {get: $f})",
        "Object.setPrototypeOf($v, $a)",
        "$v = $F",
    ],
    proto: "Function.prototype",
};

const MAP: Kind = Kind {
    make: &[
        "new Map()",
        "new Map([[1, 2], ['a', {}], [$a, $a]])",
        "new Map($l)",
        "Map.groupBy($l, $f)",
    ],
    uses: &[
        "$v.get($a)",
        "$v.set($a, $a)",
        "$v.has($a)",
        "$v.delete($a)",
        "$v.clear()",
        "$v.forEach($f)",
        "$v.entries().next()",
        "$v.keys().map($f).toArray()",
        "$v.size",
        "$v.getOrInsert($a, $a)",
        "$v.getOrInsertComputed($a, $f)",
        "[...$v]",
        "new Map($v)",
    ],
    changes: &[
        "$v.clear()",
        "$v.delete($a)",
        "for (let i = 0; i < $N; i++) $v.set(i, $a)",
        "$v.set($a, $a)",
        "$v = new Map($l)",
    ],
    proto: "Map.prototype",
};

const SET: Kind = Kind {
    make: &[
        "new Set()",
        "new Set([1, 'a', $a])",
        "new Set($l)",
        "new Set($s)",
    ],
    uses: &[
        "$v.add($a)",
        "$v.has($a)",
        "$v.delete($a)",
        "$v.clear()",
        "$v.forEach($f)",
        "=$v.union($S)",
        "=$v.intersection($S)",
        "=$v.difference($S)",
        "=$v.symmetricDifference($S)",
        "$v.isSubsetOf($S)",
        "$v.isSupersetOf($S)",
        "$v.isDisjointFrom($S)",
        "$v.values().next()",
        "$v.size",
        "$v.entries().drop($n).toArray()",
        "[...$v]",
    ],
    changes: &[
        "$v.clear()",
        "$v.delete($a)",
        "for (let i = 0; i < $N; i++) $v.add(i)",
        "$v.add($a)",
        "$v = new Set($l)",
    ],
    proto: "Set.prototype",
};

const WEAK: Kind = Kind {
    make: &[
        "new WeakMap()",
        "new WeakSet()",
        "new WeakRef($O)",
        "new FinalizationRegistry($f)",
        "new WeakMap([[$O, $a]])",
    ],
    uses: &[
        "$v.set($O, $a)",
        "$v.get($O)",
        "$v.has($a)",
        "$v.delete($a)",
        "$v.add($O)",
        "$v.deref()",
        "$v.register($O, $a, $O)",
        "$v.unregister($O)",
        "$v.getOrInsertComputed($O, $f)",
    ],
    changes: &["$v.set($O, $a)", "$v.add($O)", "$v = new WeakMap()"],
    proto: "WeakMap.prototype",
};

const RE: Kind = Kind {
    make: &[
        "new RegExp($p, $g)",
        "/a|b/g",
        "new RegExp('(\\\\d+)-(?<y>\\\\d+)', 'dgu')",
        "new RegExp('(?<=a)b|(?<!c)d', 'y')",
        "new RegExp('[\\\\p{L}--[a-z]]', 'v')",
        "RegExp($R)",
        "new RegExp($R, $g)",
        "/(?:)/",
    ],
    uses: &[
        "$v.exec($s)",
        "$v.test($s)",
        "$v.toString()",
        "$v.compile($p, $g)",
        "$v[Symbol.replace]($s, $f)",
        "$v[Symbol.replace]($s, $s)",
        "$v[Symbol.split]($s, $n)",
        "$v[Symbol.match]($s)",
        "$v[Symbol.matchAll]($s).next()",
        "$v[Symbol.search]($s)",
        "$v.flags",
        "$v.source",
        "$s.replace($v, $s)",
    ],
    changes: &[
        "$v.lastIndex = $n",
        "$v.compile($p, $g)",
        "Object.defineProperty($v, 'exec', {value: $f})",
        "$v.exec = $f",
        "Object.defineProperty($v, 'flags', {get: $f})",
        "Object.setPrototypeOf($v, $a)",
        "$v = $R",
    ],
    proto: "RegExp.prototype",
};

const PROXY: Kind = Kind {
    make: &[
        "new Proxy($O, $H)",
        "Proxy.revocable($O, $H).proxy",
        "new Proxy(function () {}, $H)",
        "new Proxy([1, 2, 3], $H)",
        "new Proxy($A, $H)",
        "(function () { const r = Proxy.revocable({}, $H); r.revoke(); return r.proxy; })()",
    ],
    uses: &[
        "$v.x",
        "$v[$k]",
        "$v[$k] = $a",
        "$v()",
        "new $v()",
        "Object.keys($v)",
        "Reflect.ownKeys($v)",
        "Object.getOwnPropertyDescriptors($v)",
        "Array.isArray($v)",
        "typeof $v",
        "$k in $v",
        "Object.getPrototypeOf($v)",
        "Object.isFrozen($v)",
        "JSON.stringify($v)",
        "[...$v]",
        "Object.assign({}, $v)",
        "Array.prototype.slice.call($v)",
    ],
    changes: &[
        "$v.x = $a",
        "delete $v[$k]",
        "Object.defineProperty($v, $k, $d)",
        "Object.preventExtensions($v)",
        "$v = new Proxy($v, $H)",
    ],
    proto: "Object.prototype",
};

const PROM: Kind = Kind {
    make: &[
        "Promise.resolve($a)",
        "Promise.reject($a)",
        "new Promise($f)",
        "new Promise((res, rej) => { $m; res($a); })",
        "Promise.all($l)",
        "Promise.race($l)",
        "Promise.allSettled($l)",
        "Promise.any($l)",
        "Promise.withResolvers().promise",
        "Promise.try($F, $a)",
        "Array.fromAsync($l, $f)",
        "(async () => { await $a; $m; return $a; })()",
    ],
    uses: &[
        "=$v.then($f, $f)",
        "=$v.catch($f)",
        "=$v.finally($f)",
        "Promise.resolve($v)",
        "(async () => { $m; return await $v; })()",
    ],
    changes: &[
        "$v.then = $f",
        "Object.defineProperty($v, 'constructor', {get: $f})",
        "$v = $P",
    ],
    proto: "Promise.prototype",
};

const DATE: Kind = Kind {
    make: &[
        "new Date($n)",
        "new Date($s)",
        "new Date($n, $n, $n, $n, $n, $n, $n)",
        "new Date(8.64e15)",
        "new Date(NaN)",
        "new Date($a)",
    ],
    uses: &[
        "$v.getTime()",
        "$v.setTime($n)",
        "$v.setFullYear($n, $n, $n)",
        "$v.toISOString()",
        "$v.toString()",
        "$v.toLocaleString($L, $o)",
        "$v.toLocaleDateString($L, $o)",
        "$v.toLocaleTimeString($L, $o)",
        "$v.toJSON()",
        "$v.setMonth($n)",
        "$v.setHours($n, $n, $n, $n)",
        "$v.toUTCString()",
        "$v.getTimezoneOffset()",
        "$v.toTemporalInstant()",
        "$v[Symbol.toPrimitive]($s)",
        "Date.UTC($n, $n, $n)",
        "Date.parse($s)",
    ],
    changes: &["$v.setTime($n)", "$v.setFullYear($n)", "$v = new Date($n)"],
    proto: "Date.prototype",
};

const ITER: Kind = Kind {
    make: &[
        "[1, 2, 3].values()",
        "(function* () { yield $a; $m; yield $a; })()",
        "$A[Symbol.iterator]()",
        "Iterator.from($l)",
        "$s[Symbol.iterator]()",
        "$A.values().map($f)",
        "new Map([[1, 2]]).entries()",
        "$s.matchAll($R)",
        "Iterator.concat($l, $l)",
    ],
    uses: &[
        "$v.next()",
        "$v.return($a)",
        "$v.throw($a)",
        "$v.map($f).toArray()",
        "$v.filter($f).next()",
        "$v.take($n).toArray()",
        "$v.drop($n).next()",
        "$v.flatMap($f).next()",
        "$v.reduce($f, $a)",
        "$v.toArray()",
        "$v.forEach($f)",
        "$v.some($f)",
        "$v.find($f)",
        "[...$v]",
    ],
    changes: &["$v.next()", "$v.next = $f", "$v.return = $f"],
    proto: "Iterator.prototype",
};

const ERR: Kind = Kind {
    make: &[
        "new Error($s, {cause: $a})",
        "new TypeError($s)",
        "new AggregateError($l, $s)",
        "new RangeError($a)",
        "Error($s)",
        "new SuppressedError($a, $a, $s)",
        "(function () { try { null.x; } catch (e) { return e; } })()",
    ],
    uses: &[
        "$v.toString()",
        "$v.stack",
        "$v.message",
        "$v.cause",
        "String($v)",
        "JSON.stringify($v)",
        "Error.prototype.toString.call($a)",
    ],
    changes: &[
        "$v.message = $a",
        "$v.name = $a",
        "$v.cause = $v",
        "Error.captureStackTrace($v)",
        "$v = new Error($s, {cause: $v})",
    ],
    proto: "Error.prototype",
};

const NUM_FMT: Kind = Kind {
    make: &[
        "new Intl.NumberFormat($L, $o)",
        "new Intl.NumberFormat($L, {style: 'currency', currency: $s})",
        "new Intl.NumberFormat($L, {notation: 'compact', maximumFractionDigits: $n})",
        "new Intl.NumberFormat($L, {style: 'unit', unit: $s, unitDisplay: 'long'})",
        "new Intl.PluralRules($L, $o)",
    ],
    uses: &[
        "$v.format($a)",
        "$v.formatToParts($a)",
        "$v.formatRange($a, $a)",
        "$v.formatRangeToParts($a, $a)",
        "$v.resolvedOptions()",
        "$v.select($n)",
        "$v.selectRange($n, $n)",
    ],
    changes: &["$v = new Intl.NumberFormat($L, $o)"],
    proto: "Intl.NumberFormat.prototype",
};

const DATE_FMT: Kind = Kind {
    make: &[
        "new Intl.DateTimeFormat($L, $o)",
        "new Intl.DateTimeFormat($L, {dateStyle: 'full', timeStyle: 'long', timeZone: $s})",
        "new Intl.DateTimeFormat($L, {calendar: $s, era: 'long', hour12: $t})",
        "new Intl.RelativeTimeFormat($L, $o)",
    ],
    uses: &[
        "$v.format($a)",
        "$v.formatToParts($a)",
        "$v.formatRange($a, $a)",
        "$v.formatRangeToParts($a, $a)",
        "$v.resolvedOptions()",
        "$v.format($n, $s)",
    ],
    changes: &["$v = new Intl.DateTimeFormat($L, $o)"],
    proto: "Intl.DateTimeFormat.prototype",
};

const COLLATOR: Kind = Kind {
    make: &[
        "new Intl.Collator($L, $o)",
        "new Intl.Collator($L, {sensitivity: $s, numeric: $t, caseFirst: $s})",
        "new Intl.ListFormat($L, $o)",
        "new Intl.DisplayNames($L, {type: $s})",
    ],
    uses: &[
        "$v.compare($s, $s)",
        "$A.sort($v.compare)",
        "$v.resolvedOptions()",
        "$v.format($l)",
        "$v.formatToParts($l)",
        "$v.of($s)",
    ],
    changes: &["$v = new Intl.Collator($L, $o)"],
    proto: "Intl.Collator.prototype",
};

const SEGMENTER: Kind = Kind {
    make: &[
        "new Intl.Segmenter($L, {granularity: $s})",
        "new Intl.Segmenter($L, $o)",
        "new Intl.Locale($s, $o)",
    ],
    uses: &[
        "[...$v.segment($s)]",
        "$v.segment($s).containing($n)",
        "$v.resolvedOptions()",
        "$v.maximize()",
        "$v.minimize()",
        "$v.getWeekInfo()",
        "$v.toString()",
    ],
    changes: &["$v = new Intl.Segmenter($L, $o)"],
    proto: "Intl.Segmenter.prototype",
};

const PLAIN: Kind = Kind {
    make: &[
        "Temporal.PlainDate.from($X)",
        "new Temporal.PlainDate($n, $n, $n)",
        "Temporal.PlainDateTime.from($X)",
        "Temporal.PlainTime.from($X)",
        "Temporal.PlainYearMonth.from($X)",
        "Temporal.PlainMonthDay.from($X)",
        "new Temporal.PlainDate($n, $n, $n, $s)",
        "Temporal.Now.plainDateISO()",
    ],
    uses: &[
        "=$v.add($D, $o)",
        "=$v.subtract($D)",
        "$v.until($X, $o)",
        "$v.since($X)",
        "=$v.with($o)",
        "=$v.round($o)",
        "$v.toString($o)",
        "$v.toLocaleString($L, $o)",
        "$v.equals($X)",
        "=$v.withCalendar($s)",
        "$v.toZonedDateTime($s)",
        "$v.toPlainDateTime($X)",
        "$v.daysInMonth",
        "$v.weekOfYear",
        "$v.era",
        "Temporal.PlainDate.compare($v, $X)",
    ],
    changes: &["$v = Temporal.PlainDate.from($X)"],
    proto: "Temporal.PlainDate.prototype",
};

const DURATION: Kind = Kind {
    make: &[
        "Temporal.Duration.from($X)",
        "new Temporal.Duration($n, $n, $n, $n, $n, $n, $n, $n, $n, $n)",
        "Temporal.Duration.from({years: $n, hours: $n})",
        "Temporal.Duration.from($D)",
    ],
    uses: &[
        "=$v.add($D)",
        "=$v.subtract($D)",
        "=$v.round($o)",
        "$v.total($o)",
        "$v.toString($o)",
        "=$v.negated()",
        "=$v.with($o)",
        "$v.toLocaleString($L, $o)",
        "Temporal.Duration.compare($v, $D, $o)",
        "new Intl.DurationFormat($L, $o).format($v)",
    ],
    changes: &["$v = Temporal.Duration.from($D)"],
    proto: "Temporal.Duration.prototype",
};

const INSTANT: Kind = Kind {
    make: &[
        "Temporal.Instant.fromEpochMilliseconds($n)",
        "Temporal.Instant.fromEpochNanoseconds($b)",
        "Temporal.Instant.from($s)",
        "Temporal.Now.instant()",
    ],
    uses: &[
        "=$v.add($D)",
        "$v.until($X, $o)",
        "=$v.round($o)",
        "$v.toZonedDateTimeISO($s)",
        "$v.toString($o)",
        "$v.epochNanoseconds",
    ],
    changes: &["$v = Temporal.Instant.fromEpochMilliseconds($n)"],
    proto: "Temporal.Instant.prototype",
};

const ZONED: Kind = Kind {
    make: &[
        "Temporal.ZonedDateTime.from($X)",
        "new Temporal.ZonedDateTime($b, $s)",
        "Temporal.Now.zonedDateTimeISO($s)",
        "Temporal.ZonedDateTime.from($X, $o)",
    ],
    uses: &[
        "=$v.add($D)",
        "=$v.with($o)",
        "=$v.round($o)",
        "=$v.startOfDay()",
        "$v.getTimeZoneTransition($s)",
        "$v.toString($o)",
        "=$v.withTimeZone($s)",
        "$v.until($X, $o)",
        "$v.hoursInDay",
        "$v.toLocaleString($L, $o)",
    ],
    changes: &["$v = Temporal.ZonedDateTime.from($X)"],
    proto: "Temporal.ZonedDateTime.prototype",
};

const CLASS: Kind = Kind {
    make: &[
        "new (class extends Array { static get [Symbol.species]() { $m; return $F; } })($n)",
        "new (class extends Uint8Array {})($n)",
        "new (class extends Promise {})($f)",
        "new (class extends Map {})()",
        "new (class C { #x = $a; get x() { return this.#x; } static { $m; } })()",
        "new (class extends RegExp { exec(s) { $m; return null; } })($p)",
        "new (class extends Error { constructor() { super($s); $m; } })()",
        "new (class extends Function {})('a', $E)",
        "new (class { constructor() { return $O; } })()",
    ],
    uses: &[
        "$v.map($f)",
        "$v.filter($f)",
        "$v.slice($n)",
        "$v.concat($l)",
        "$v.splice($n, $n)",
        "$v.then($f)",
        "$v.x",
        "$v.toString()",
        "$v.exec($s)",
        "$v[Symbol.replace]($s, $s)",
        "$v[Symbol.split]($s)",
        "$v.subarray($n)",
        "$v.flat()",
        "Array.from($v)",
    ],
    changes: &[
        "$v.constructor = $a",
        "Object.defineProperty($v, 'constructor', {get: $f})",
        "Object.setPrototypeOf($v, $a)",
        "$v.length = $n",
    ],
    proto: "Array.prototype",
};

/// Calls that stand on their own.
const CALLS: &[&str] = &[
    "Object.keys($a)",
    "Object.values($a)",
    "Object.entries($a)",
    "Object.getOwnPropertyNames($a)",
    "Object.getOwnPropertyDescriptors($a)",
    "Object.assign($O, $a, $a)",
    "Object.defineProperties($O, $o)",
    "Object.groupBy($l, $f)",
    "Object.fromEntries($l)",
    "Object.is($a, $a)",
    "Object.freeze($a)",
    "Object.getPrototypeOf($a)",
    "Object.setPrototypeOf($a, $a)",
    "Object.prototype.toString.call($a)",
    "Reflect.ownKeys($a)",
    "Reflect.apply($F, $a, $l)",
    "Reflect.construct($F, $l, $F)",
    "Reflect.get($a, $k, $a)",
    "Reflect.set($a, $k, $a, $a)",
    "Reflect.defineProperty($a, $k, $d)",
    "Reflect.has($a, $k)",
    "Reflect.deleteProperty($a, $k)",
    "JSON.stringify($a, $f, $n)",
    "JSON.stringify($a, $l, $s)",
    "JSON.parse($s, $f)",
    "JSON.parse(JSON.stringify($a), $f)",
    "JSON.rawJSON($s)",
    "Array.from($l, $f)",
    "Array.of(...$l)",
    "Array.isArray($a)",
    "Array.fromAsync($l, $f)",
    "Array.prototype.concat.call($a, $a)",
    "String.fromCharCode(...$l)",
    "String.raw($o, $a)",
    "String($a)",
    "$a + ''",
    "`${$a}${$a}`",
    "Math.max(...$l)",
    "Math.sumPrecise($l)",
    "Math.hypot($a, $a)",
    "Math.clz32($a)",
    "Math.imul($a, $a)",
    "Math.round($a)",
    "Number.parseFloat($s)",
    "parseInt($s, $n)",
    "Number($a)",
    "isNaN($a)",
    "encodeURIComponent($s)",
    "decodeURIComponent($s)",
    "encodeURI($s)",
    "decodeURI($s)",
    "escape($s)",
    "unescape($s)",
    "BigInt.asIntN($n, $b)",
    "BigInt($a)",
    "Atomics.add($I, $n, $n)",
    "Atomics.compareExchange($I, $n, $a, $a)",
    "Atomics.wait($I, $n, $n, 0)",
    "Atomics.waitAsync($I, $n, $n, $n)",
    "Atomics.notify($I, $n, $n)",
    "Promise.all($l)",
    "Promise.allSettled($l)",
    "Promise.any($l)",
    "Promise.race($l)",
    "Promise.resolve($P)",
    "structuredClone($a)",
    "structuredClone($a, {transfer: $l})",
    "queueMicrotask($f)",
    "new Intl.ListFormat($L, $o).format($l)",
    "new Intl.PluralRules($L, $o).select($n)",
    "new Intl.RelativeTimeFormat($L, $o).format($n, $s)",
    "new Intl.DisplayNames($L, {type: $s}).of($s)",
    "new Intl.Locale($s, $o).maximize().toString()",
    "Intl.getCanonicalLocales($l)",
    "Intl.supportedValuesOf($s)",
    "new Intl.DurationFormat($L, $o).format($D)",
    "$a.toLocaleString($L, $o)",
    "Intl.DateTimeFormat.supportedLocalesOf($l, $o)",
    "Temporal.Duration.compare($D, $D, $o)",
    "Temporal.PlainDate.compare($X, $X)",
    "Temporal.Instant.compare($X, $X)",
    "Temporal.ZonedDateTime.from($X).toString($o)",
    "eval($E)",
    "new Function($E)()",
    "(0, eval)($E)",
    "Function('a', $E)($a)",
    "Iterator.from($l).toArray()",
    "Error.captureStackTrace($O)",
    "new Error($s).stack",
    "Symbol.keyFor($a)",
    "[...$l]",
    "({...$a})",
    "$F(...$l)",
    "new $F(...$l)",
    "$a == $a",
    "$a < $a",
    "$a + $a",
    "$a * $a",
    "$a ** $a",
    "$a % $a",
    "$a & $a",
    "$a >>> $a",
    "$a in $O",
    "$a instanceof $F",
    "typeof $a",
    "-$a",
    "~$a",
    "$a?.x",
    "$a?.[$k]",
    "$a ?? $a",
    "delete $a[$k]",
    "$a[$k]",
    "$a[$k] = $a",
];

/// Statements with their own control flow.
const STATEMENTS: &[&str] = &[
    "for (let i = 0; i < $i; i++) { $e; }",
    "for (const x of $l) { $m; }",
    "for (const k in $a) { $m; }",
    "var [a1, a2, ...a3] = $l;",
    "var {x: a1, [$k]: a2, ...a3} = $a;",
    "(async () => { for await (const x of $l) { $m; } })()",
    "(async () => { await $a; $e; })()",
    "(async () => { await null; $m; await $P; $e; })()",
    "{ const g = (function* () { $e; yield $a; $e; })(); g.next(); g.return($a); }",
    "switch ($a) { case $a: $e; break; default: $e; }",
    "with ($O) { $e; }",
    "if ($a) { $e; } else { $e; }",
    "$w: for (const x of $l) { $m; if (x) break $w; }",
    "do { $e; } while (false)",
    "try { $e; } finally { $m; }",
    "function $w(a) { $m; return a > 0 ? $w(a - 1) : $a; } $w($i)",
    "class $w extends $F { constructor() { super(); $m; } } new $w()",
    "var $w = $F; for (let i = 0; i < $i; i++) $w = $w.bind(null, i); $w(...$l)",
];

/// Deep or long structures, built in a loop of `$N` and then used.
const DEEP: &[&str] = &[
    "var $w = []; for (let i = 0; i < $N; i++) $w = [$w]; $Y",
    "var $w = {}; for (let i = 0; i < $N; i++) $w = {a: $w}; $Y",
    "var $w = {}; for (let i = 0; i < $N; i++) $w = new Proxy($w, {}); $Y",
    "var $w = {}; for (let i = 0; i < $N; i++) $w = Object.create($w); $Y",
    "var $w = function () { return 1; }; for (let i = 0; i < $N; i++) $w = $w.bind(null, i); $Y",
    "var $w = Promise.resolve(1); for (let i = 0; i < $N; i++) $w = $w.then((x) => x); $Y",
    "var $w = new Error('e'); for (let i = 0; i < $N; i++) $w = new Error('e' + i, {cause: $w}); $Y",
    "var $w = () => 0; for (let i = 0; i < $N; i++) $w = ((f) => () => f())($w); $Y",
    "var $w = []; $w[$n] = 1; $Y",
    "var $w = new Array($N).fill($a); $Y",
    "var $w = 'x'.repeat($N); $Y",
    "var $w = [1]; for (let i = 0; i < $N; i++) $w = new Map([[i, $w]]); $Y",
    "function* $w(n) { if (n > 0) yield* $w(n - 1); yield n; } [...$w($N)]",
    "async function $w(n) { if (n > 0) await $w(n - 1); return n; } $w($N)",
    "function $w(n) { return n > 0 ? $w(n - 1) + 1 : 0; } $w($N)",
    "var $w = new RegExp('('.repeat($N) + 'a' + ')'.repeat($N)); $w.exec('a')",
    "var $w = new RegExp('(?:a|b)*'.repeat($i) + 'c'); $w.exec('ab'.repeat($N))",
    "var $w = /(a*)*b/; $w.exec('a'.repeat($N))",
    "var $w = /(?:(a)|b)*\\1/u; $w.test('ab'.repeat($N))",
    "Math.max.apply(null, new Array($N).fill(1))",
    "Reflect.apply(Math.max, null, {length: $N})",
    "[].concat(...new Array($N).fill([1]))",
    "String.fromCharCode(...new Array($N).fill(0xD800))",
    "JSON.parse('['.repeat($N) + ']'.repeat($N))",
    "JSON.parse('{\"a\":'.repeat($N) + '1' + '}'.repeat($N))",
    "var $w = {}; $w.toJSON = () => $w; JSON.stringify($w)",
    "var $w = {}; $w.self = $w; JSON.stringify($w)",
    "var $w = [1]; $w.push($w); $w.join()",
    "var $w = {get x() { return $w.x; }}; $w.x",
    "var $w = {valueOf() { return +$w; }}; +$w",
    "var $w = {}; $w[Symbol.toPrimitive] = () => $w; `${$w}`",
    "var $w = new Proxy({}, {get: (t, k, r) => r[k]}); $w.x",
    "var $w = new Proxy(function () {}, {apply: (t, a, args) => $w()}); $w()",
];

/// Ways to use a deep structure `$w`.
const DEEP_USES: &[&str] = &[
    "JSON.stringify($w)",
    "String($w)",
    "$w.flat(Infinity)",
    "$w.toString()",
    "structuredClone($w)",
    "Array.prototype.join.call($w)",
    "$w.toLocaleString()",
    "Object.prototype.toString.call($w)",
    "[$w].flat($N)",
    "`${$w}`",
    "$w == 1",
    "$w.x",
    "'x' in $w",
    "Object.keys($w)",
    "typeof $w",
    "Array.isArray($w)",
    "$w instanceof Object",
    "$w()",
    "new $w()",
    "$w.name",
    "$w.stack",
    "new AggregateError([$w])",
    "$w.then((x) => x)",
    "for (const k in $w) {}",
    "Object.getPrototypeOf($w)",
    "$w.length",
    "$w.sort()",
    "$w.reverse()",
    "$w.at(-1)",
    "$w.normalize('NFKD')",
    "$w.split('')",
    "$w.toUpperCase()",
    "new Set($w)",
    "[...$w]",
    "eval($w)",
];

/// Changes to builtins that every later native operation sees.
const GLOBAL_CHANGES: &[&str] = &[
    "Array.prototype[$i] = $a",
    "Object.defineProperty(Array.prototype, $i, {get() { $m; return $a; }, configurable: true})",
    "Object.prototype[$k] = $a",
    "Array.prototype[Symbol.iterator] = $F",
    "Promise.prototype.then = $f",
    "Object.defineProperty(Object.prototype, 'then', {get: $f, configurable: true})",
    "RegExp.prototype.exec = $f",
    "String.prototype[Symbol.split] = $f",
    "Object.defineProperty(Array, Symbol.species, {get: $f, configurable: true})",
    "Object.prototype.toJSON = $f",
    "Object.setPrototypeOf(Array.prototype, $a)",
    "delete Array.prototype[Symbol.iterator]",
    "Error.stackTraceLimit = $n",
    "Error.prepareStackTrace = $f",
    "Object.defineProperty(Object.prototype, 'constructor', {get: $f, configurable: true})",
    "Array.prototype.constructor = $F",
    "Object.defineProperty(ArrayBuffer.prototype, 'constructor', {get: $f})",
    "Object.prototype[Symbol.toPrimitive] = $f",
    "Object.defineProperty(Object.prototype, 'length', {get: $f, configurable: true})",
    "Object.freeze(Array.prototype)",
    "Symbol.prototype[Symbol.toPrimitive] = $f",
    "Iterator.prototype.next = $f",
    "Map.prototype.set = $f",
    "Object.defineProperty(RegExp.prototype, 'flags', {get: $f})",
];

const NUMBERS: &[&str] = &[
    "0",
    "-0",
    "1",
    "-1",
    "2",
    "3",
    "7",
    "8",
    "16",
    "64",
    "255",
    "256",
    "1024",
    "65535",
    "65536",
    "2 ** 31 - 1",
    "2 ** 31",
    "-(2 ** 31)",
    "2 ** 32 - 1",
    "2 ** 32",
    "2 ** 53 - 1",
    "2 ** 53",
    "-(2 ** 53 - 1)",
    "Number.MAX_VALUE",
    "Number.MIN_VALUE",
    "Number.EPSILON",
    "NaN",
    "Infinity",
    "-Infinity",
    "1e21",
    "0.5",
    "-0.5",
    "1.5",
    "4294967294",
    "1e-7",
    "8.64e15",
    "8.64e15 + 1",
    "100",
    "1e6",
    "-(2 ** 32)",
];

const COUNTS: &[&str] = &[
    "8", "100", "1000", "10000", "100000", "1000000", "3", "50", "5000", "2 ** 20",
];

const STRINGS: &[&str] = &[
    "''",
    "'a'",
    "'abc'",
    "'\\uD800'",
    "'\\uDC00x'",
    "'a\\uD83D'",
    "'\\uD83D\\uDE00'",
    "'\\u0130'",
    "'\\u00DF'",
    "'\\u0345\\u03A3'",
    "'\\x00'",
    "'\\u2028'",
    "'x'.repeat(1000)",
    "'x'.repeat(65536)",
    "'\\uD800'.repeat(1 << 20)",
    "'ab'.repeat(1 << 22)",
    "'1e21'",
    "'-0'",
    "'0x10'",
    "'__proto__'",
    "'constructor'",
    "'length'",
    "'toString'",
    "'then'",
    "'2020-01-01T00:00:00Z'",
    "'en-US'",
    "'P1Y2M'",
    "'4294967295'",
    "'-1'",
    "'NFC'",
    "'NFKD'",
    "'$&$1$<n>$$'",
    "'%E0%A4%A'",
    "'a,b,,c'",
    "'UTC'",
    "'America/New_York'",
    "'+01:00'",
    "'day'",
    "'hour'",
    "'grapheme'",
    "'word'",
    "'base'",
    "'region'",
    "'hebrew'",
    "'islamic-umalqura'",
    "'EUR'",
    "'kilometer-per-hour'",
    "'ZmF6Zg=='",
    "'deadbeef'",
    "'\\u0000\\u0001\\uFFFF'",
    "'\\u{10FFFF}'",
    "'a\\u0300\\u0301\\u0302'",
    "'\\u1100\\u1161\\u11A8'",
    "'\\u0E01\\u0E32\\u0E23'",
];

const KEYS: &[&str] = &[
    "0",
    "1",
    "'x'",
    "'length'",
    "'__proto__'",
    "'constructor'",
    "'then'",
    "'prototype'",
    "'lastIndex'",
    "'byteLength'",
    "Symbol.iterator",
    "Symbol.toPrimitive",
    "Symbol.species",
    "Symbol.isConcatSpreadable",
    "Symbol.toStringTag",
    "Symbol.hasInstance",
    "Symbol.match",
    "Symbol.replace",
    "Symbol.unscopables",
    "Symbol.asyncIterator",
    "2 ** 32 - 2",
    "2 ** 32 - 1",
    "2 ** 53",
    "-0",
    "'-0'",
    "1.5",
    "NaN",
    "'10'",
];

const LOCALES: &[&str] = &[
    "'en-US'",
    "undefined",
    "'de'",
    "'ar-EG-u-nu-arab'",
    "'ja-JP-u-ca-japanese'",
    "'zh-Hant-TW'",
    "'th-u-nu-thai'",
    "'x'",
    "[]",
    "['en', 'fr']",
    "'en-u-co-phonebk-kf-upper'",
    "'he-IL-u-ca-hebrew'",
    "'tr'",
    "'lt'",
    "'und'",
    "'en-GB-u-hc-h24-fw-mon'",
];

const TYPED_ARRAYS: &[&str] = &[
    "Uint8Array",
    "Int8Array",
    "Uint8ClampedArray",
    "Int16Array",
    "Uint16Array",
    "Int32Array",
    "Uint32Array",
    "Float16Array",
    "Float32Array",
    "Float64Array",
    "BigInt64Array",
    "BigUint64Array",
];

const BIGINTS: &[&str] = &[
    "0n",
    "1n",
    "-1n",
    "2n ** 63n",
    "2n ** 64n - 1n",
    "-(2n ** 63n)",
    "123456789012345678901234567890n",
    "2n ** 1000n",
    "64n",
    "-(2n ** 1024n)",
];

const TEMPORAL_LIKE: &[&str] = &[
    "'2020-01-01'",
    "'2020-01-01T00:00:00Z'",
    "'2020-01-01T00:00[America/New_York]'",
    "'P1Y2M3DT4H'",
    "'+275760-09-13'",
    "'-271821-04-19T00:00:00Z'",
    "'1970-01-01T00:00:00+00:00[UTC][u-ca=hebrew]'",
    "'2024-02-29T02:30[Europe/London]'",
    "'12:34:56.789123456'",
    "'--12-31'",
    "'2020-W01-1'",
    "{year: $n, month: $n, day: $n}",
    "{year: 2020, month: 1, day: 1, get hour() { $m; return 1; }}",
    "{year: 2020, monthCode: 'M05L', day: 1, calendar: 'hebrew'}",
    "{timeZone: $s, year: 2020, month: 3, day: 8, hour: 2}",
];

const DURATION_LIKE: &[&str] = &[
    "'P1D'",
    "'PT1H'",
    "'-P1Y'",
    "'P1Y2M3W4DT5H6M7.123456789S'",
    "{days: $n}",
    "{hours: $n, get months() { $m; return 1; }}",
    "{years: 1, months: -1}",
    "{nanoseconds: 2 ** 53, seconds: $n}",
    "{milliseconds: $n, microseconds: $n}",
];

const OPTION_KEYS: &[&str] = &[
    "style",
    "currency",
    "unit",
    "notation",
    "maximumFractionDigits",
    "minimumIntegerDigits",
    "maximumSignificantDigits",
    "timeZone",
    "calendar",
    "numberingSystem",
    "hour12",
    "hourCycle",
    "dateStyle",
    "timeStyle",
    "granularity",
    "sensitivity",
    "type",
    "smallestUnit",
    "largestUnit",
    "roundingIncrement",
    "roundingMode",
    "relativeTo",
    "overflow",
    "disambiguation",
    "offset",
    "fractionalSecondDigits",
    "localeMatcher",
    "usage",
    "numeric",
    "maxByteLength",
    "cause",
    "transfer",
    "length",
    "raw",
    "alphabet",
    "lastChunkHandling",
    "unit",
    "style",
    "signDisplay",
    "useGrouping",
];

const PROXY_TRAPS: &[&str] = &[
    "get(t, k, r) { $m; return Reflect.get(t, k, r); }",
    "get(t, k, r) { $m; return $a; }",
    "set(t, k, v, r) { $m; return Reflect.set(t, k, v, r); }",
    "has(t, k) { $m; return $t; }",
    "deleteProperty(t, k) { $m; return Reflect.deleteProperty(t, k); }",
    "ownKeys(t) { $m; return Reflect.ownKeys(t); }",
    "ownKeys(t) { $m; return ['a', 'a', '0']; }",
    "getOwnPropertyDescriptor(t, k) { $m; return Reflect.getOwnPropertyDescriptor(t, k); }",
    "getOwnPropertyDescriptor(t, k) { $m; return {value: $a, configurable: true, enumerable: true, writable: true}; }",
    "defineProperty(t, k, d) { $m; return Reflect.defineProperty(t, k, d); }",
    "getPrototypeOf(t) { $m; return $a; }",
    "setPrototypeOf(t, p) { $m; return $t; }",
    "isExtensible(t) { $m; return Reflect.isExtensible(t); }",
    "preventExtensions(t) { $m; return Reflect.preventExtensions(t); }",
    "apply(t, self, args) { $m; return $a; }",
    "construct(t, args, nt) { $m; return $O; }",
];

const PATTERN_ATOMS: &[&str] = &[
    "a",
    ".",
    "\\d",
    "\\w",
    "\\b",
    "[a-z]",
    "[^\\uD800-\\uDFFF]",
    "\\p{L}",
    "\\P{Script=Greek}",
    "\\u{1F600}",
    "\\uD83D",
    "^",
    "$",
    "\\1",
    "\\k<n>",
    "\\cJ",
    "[\\q{abc|d}]",
    "[\\w--\\d]",
    "[a&&b]",
    "\\S",
    "\\0",
    "[]",
    "[^]",
    "\\B",
    "x",
    "\\u0130",
];

const PATTERN_QUANTIFIERS: &[&str] = &[
    "*", "+", "?", "*?", "+?", "{2}", "{2,}", "{0,3}", "{0,4294967295}", "{4294967296}",
];

const FLAGS: &[&str] = &[
    "''", "'g'", "'i'", "'u'", "'v'", "'y'", "'d'", "'gimsuy'", "'giv'", "'dgy'", "'s'", "'m'",
    "'uv'", "'ig'",
];

/// A program under construction.
struct Gen<'a> {
    u: Unstructured<'a>,
    out: String,
    vars: Vec<Ty>,
    fresh: u32,
    depth: u32,
    /// How many callbacks enclose the current point, whose parameters
    /// `a`, `b` and `c` are in scope.
    callbacks: u32,
    /// How many strict functions or class bodies enclose the current
    /// point, where `with` is an early error.
    strict: u32,
}

impl<'a> Gen<'a> {
    fn new() -> Self {
        let mut generator = Gen {
            u: Unstructured::new(&[]),
            out: String::with_capacity(4096),
            vars: Vec::new(),
            fresh: 0,
            depth: 0,
            callbacks: 0,
            strict: 0,
        };
        for (index, (ty, source)) in PRELUDE.iter().enumerate() {
            generator.out.push_str(&format!("try {{ var v{index} = {source}; }} catch (e) {{}}\n"));
            generator.vars.push(*ty);
        }
        generator
    }

    /// A number below `n`, or 0 once the input runs out.
    fn below(&mut self, n: usize) -> usize {
        if n <= 1 {
            0
        } else {
            self.u.choose_index(n).unwrap_or(0)
        }
    }

    /// True with about `percent` in 100, and false once the input runs out.
    fn chance(&mut self, percent: u32) -> bool {
        let byte = u8::arbitrary(&mut self.u).unwrap_or(0);
        u32::from(byte) * 100 >= (100 - percent.min(100)) * 256
    }

    fn pick(&mut self, items: &[&'static str]) -> &'static str {
        items[self.below(items.len())]
    }

    /// Whether slots should take their simplest forms.
    fn shallow(&self) -> bool {
        self.depth >= MAX_DEPTH || self.out.len() > SOFT_SIZE
    }

    /// A variable of kind `ty`, if there is one.
    fn var_of(&mut self, ty: Ty) -> Option<String> {
        let count = self.vars.iter().filter(|&&t| t == ty).count();
        if count == 0 {
            return None;
        }
        let nth = self.below(count);
        let index = self
            .vars
            .iter()
            .enumerate()
            .filter(|(_, t)| **t == ty)
            .nth(nth)
            .map(|(index, _)| index)?;
        Some(format!("v{index}"))
    }

    fn any_var(&mut self) -> Option<(String, Ty)> {
        if self.vars.is_empty() {
            return None;
        }
        let index = self.below(self.vars.len());
        Some((format!("v{index}"), self.vars[index]))
    }

    fn top_statement(&mut self) {
        // In a planted build, a piece that starts with `P` calls one of
        // the planted failures.
        #[cfg(sandbolt_fuzz_planted)]
        if self.u.peek_bytes(1) == Some(b"P") {
            let _ = self.u.bytes(1);
            let name = crate::planted::GLOBALS[self.below(crate::planted::GLOBALS.len())];
            self.out.push_str(&format!("try {{ {name}(); }} catch (e) {{}}\n"));
            return;
        }
        let before = self.out.len();
        self.out.push_str("try { ");
        self.statement(true);
        self.out.push_str(" } catch (e) {}\n");
        debug_assert!(self.out.len() > before);
        self.depth = 0;
        self.callbacks = 0;
        self.strict = 0;
    }

    /// One statement. At the top level it may declare a variable that
    /// later statements use.
    fn statement(&mut self, top: bool) {
        match self.below(16) {
            0 | 1 => self.declare(top),
            2..=5 => self.use_var(top),
            6 => self.generic_call(),
            7 | 8 => {
                let call = self.pick(CALLS);
                self.expression_statement(call, None);
            }
            9 => self.change(),
            10 if !self.shallow() => {
                let template = self.pick(DEEP);
                self.expand_statement(template, None);
            }
            11 if !self.shallow() => {
                let mut template = self.pick(STATEMENTS);
                if self.strict > 0 && template.starts_with("with") {
                    template = "if ($a) { $e; } else { $e; }";
                }
                self.expand_statement(template, None);
            }
            12 => {
                let template = self.pick(GLOBAL_CHANGES);
                self.expand_statement(template, None);
                self.out.push(';');
            }
            13 => {
                self.out.push_str("eval(");
                self.slot(b'E', None, &mut None);
                self.out.push_str(");");
            }
            14 => {
                self.out.push_str("new RegExp(");
                self.slot(b'p', None, &mut None);
                self.out.push_str(", ");
                self.slot(b'g', None, &mut None);
                self.out.push_str(")[");
                let method = self.pick(&[
                    "Symbol.replace](",
                    "'exec'](",
                    "Symbol.split](",
                    "Symbol.matchAll](",
                    "Symbol.match](",
                ]);
                self.out.push_str(method);
                self.slot(b's', None, &mut None);
                self.out.push_str(", ");
                self.slot(b'f', None, &mut None);
                self.out.push_str(");");
            }
            _ => self.use_var(top),
        }
    }

    /// `var vN = <a new value>`, or at depth a plain expression.
    fn declare(&mut self, top: bool) {
        let ty = ALL_TYPES[self.below(ALL_TYPES.len())];
        let template = self.pick(kind(ty).make);
        if top {
            let index = self.vars.len();
            self.out.push_str(&format!("var v{index} = "));
            self.expand(template, None, &mut None);
            self.out.push(';');
            self.vars.push(ty);
        } else {
            self.expression_statement(template, None);
        }
    }

    /// A use of a variable, which may become a new variable of its kind.
    fn use_var(&mut self, top: bool) {
        let Some((name, ty)) = self.any_var() else {
            return;
        };
        let template = self.pick(kind(ty).uses);
        if let Some(same) = template.strip_prefix('=') {
            if top && self.chance(40) {
                let index = self.vars.len();
                self.out.push_str(&format!("var v{index} = "));
                self.expand(same, Some(&name), &mut None);
                self.out.push(';');
                self.vars.push(ty);
                return;
            }
            self.expression_statement(same, Some(&name));
        } else {
            self.expression_statement(template, Some(&name));
        }
    }

    /// A method of one kind called on a value of any kind, such as
    /// `Array.prototype.sort.call(target, comparator)`.
    fn generic_call(&mut self) {
        let ty = ALL_TYPES[self.below(ALL_TYPES.len())];
        let kind = kind(ty);
        let template = self.pick(kind.uses);
        let template = template.strip_prefix('=').unwrap_or(template);
        let Some(rest) = template.strip_prefix("$v.") else {
            return self.expression_statement(template, None);
        };
        let Some(open) = rest.find('(') else {
            return self.expression_statement(template, None);
        };
        let (method, arguments) = rest.split_at(open);
        if !method.bytes().all(|b| b.is_ascii_alphanumeric())
            || closing_paren(arguments) != Some(arguments.len() - 1)
        {
            return self.expression_statement(template, None);
        }
        let arguments = &arguments[1..arguments.len() - 1];
        self.out.push('(');
        self.out.push_str(kind.proto);
        self.out.push('.');
        self.out.push_str(method);
        self.out.push_str(".call(");
        self.slot(b'a', None, &mut None);
        if !arguments.is_empty() {
            self.out.push_str(", ");
            self.expand(arguments, None, &mut None);
        }
        self.out.push_str("));");
    }

    /// A change to a variable or, sometimes, to a builtin.
    fn change(&mut self) {
        if self.vars.is_empty() || self.chance(12) {
            let template = self.pick(GLOBAL_CHANGES);
            self.expand_statement(template, None);
            self.out.push(';');
            return;
        }
        let Some((name, ty)) = self.any_var() else {
            return;
        };
        let template = self.pick(kind(ty).changes);
        self.expand_statement(template, Some(&name));
        self.out.push(';');
    }

    fn expression_statement(&mut self, template: &str, this: Option<&str>) {
        self.out.push('(');
        self.expand(template, this, &mut None);
        self.out.push_str(");");
    }

    fn expand_statement(&mut self, template: &str, this: Option<&str>) {
        self.expand(template, this, &mut None);
    }

    /// Writes `template` with each slot filled.
    fn expand(&mut self, template: &str, this: Option<&str>, fresh: &mut Option<String>) {
        let strict = template.contains("class") || template.contains("use strict");
        self.strict += u32::from(strict);
        let bytes = template.as_bytes();
        let mut start = 0;
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'$' && i + 1 < bytes.len() && bytes[i + 1].is_ascii_alphabetic() {
                self.out.push_str(&template[start..i]);
                self.depth += 1;
                self.slot(bytes[i + 1], this, fresh);
                self.depth -= 1;
                i += 2;
                start = i;
            } else {
                i += 1;
            }
        }
        self.out.push_str(&template[start..]);
        self.strict -= u32::from(strict);
    }

    /// Writes an expression in parentheses, so it binds as one operand
    /// wherever a template puts it.
    fn wrapped(&mut self, template: &str, this: Option<&str>) {
        self.out.push('(');
        self.expand(template, this, &mut None);
        self.out.push(')');
    }

    /// Fills one slot. See the list above the kinds.
    fn slot(&mut self, slot: u8, this: Option<&str>, fresh: &mut Option<String>) {
        match slot {
            b'v' => match this {
                Some(name) => self.out.push_str(name),
                None => self.slot(b'a', None, fresh),
            },
            b'w' => {
                let name = fresh.get_or_insert_with(|| {
                    self.fresh += 1;
                    format!("w{}", self.fresh)
                });
                let name = name.clone();
                self.out.push_str(&name);
            }
            b'Y' => {
                let template = self.pick(DEEP_USES);
                self.expand(template, this, fresh);
            }
            b'a' => self.any(),
            b'n' => self.number(),
            b'i' => {
                let n = self.below(17);
                self.out.push_str(&n.to_string());
            }
            b'N' => {
                let count = self.pick(COUNTS);
                self.out.push('(');
                self.out.push_str(count);
                self.out.push(')');
            }
            b's' => self.string(),
            b'b' => {
                if !self.shallow() && self.chance(15) {
                    let name = self.var_of(Ty::Big);
                    if let Some(name) = name {
                        return self.out.push_str(&name);
                    }
                }
                let big = self.pick(BIGINTS);
                self.out.push('(');
                self.out.push_str(big);
                self.out.push(')');
            }
            b't' => {
                let value = self.pick(&["true", "false"]);
                self.out.push_str(value);
            }
            b'k' => self.key(),
            b'l' => self.iterable(),
            b'o' => self.object(),
            b'd' => self.descriptor(),
            b'f' => self.callback(),
            b'c' => self.comparator(),
            b'H' => self.handler(),
            b'm' => self.mutation(),
            b'e' => self.nested(),
            b'p' => self.pattern(),
            b'g' => {
                let flags = self.pick(FLAGS);
                self.out.push_str(flags);
            }
            b'E' => self.eval_text(),
            b'L' => {
                let locale = self.pick(LOCALES);
                self.out.push_str(locale);
            }
            b'T' => {
                let name = self.pick(TYPED_ARRAYS);
                self.out.push_str(name);
            }
            b'A' => self.value_of(Ty::Arr),
            b'F' => self.value_of(Ty::Func),
            b'B' => self.value_of(Ty::Buf),
            b'R' => self.value_of(Ty::Re),
            b'W' => self.value_of(Ty::Typed),
            b'P' => {
                if self.chance(30) && !self.shallow() {
                    self.wrapped(
                        "{then(res, rej) { $m; res($a); }}",
                        None,
                    );
                } else {
                    self.value_of(Ty::Prom);
                }
            }
            b'S' => {
                if self.chance(30) && !self.shallow() {
                    self.wrapped(
                        "{size: $n, has(x) { $m; return $t; }, keys() { $m; return $A.values(); }}",
                        None,
                    );
                } else {
                    self.value_of(Ty::Set);
                }
            }
            b'I' => {
                if self.chance(50) {
                    self.out.push_str("v20");
                } else {
                    self.out.push_str("(new Int32Array(new SharedArrayBuffer(16)))");
                }
            }
            b'O' => {
                const OBJECT_KINDS: [Ty; 9] = [
                    Ty::Obj,
                    Ty::Arr,
                    Ty::Typed,
                    Ty::Map,
                    Ty::Proxy,
                    Ty::Func,
                    Ty::Re,
                    Ty::Class,
                    Ty::Err,
                ];
                let ty = OBJECT_KINDS[self.below(OBJECT_KINDS.len())];
                self.value_of(ty);
            }
            b'X' => {
                if self.chance(30) {
                    let ty = [Ty::Plain, Ty::Zoned, Ty::Instant, Ty::Duration][self.below(4)];
                    if let Some(name) = self.var_of(ty) {
                        return self.out.push_str(&name);
                    }
                }
                let template = self.pick(TEMPORAL_LIKE);
                self.wrapped(template, None);
            }
            b'D' => {
                if self.chance(30) {
                    if let Some(name) = self.var_of(Ty::Duration) {
                        return self.out.push_str(&name);
                    }
                }
                let template = self.pick(DURATION_LIKE);
                self.wrapped(template, None);
            }
            _ => self.out.push_str("undefined"),
        }
    }

    /// A variable of kind `ty`, or a new value of it.
    fn value_of(&mut self, ty: Ty) {
        if self.shallow() || self.chance(60) {
            if let Some(name) = self.var_of(ty) {
                return self.out.push_str(&name);
            }
        }
        let make = kind(ty).make;
        // The first template of each kind is its simplest.
        let template = if self.shallow() { make[0] } else { self.pick(make) };
        self.wrapped(template, None);
    }

    fn any(&mut self) {
        if self.shallow() {
            return match self.below(4) {
                0 => self.number(),
                1 => self.string(),
                _ => match self.any_var() {
                    Some((name, _)) => self.out.push_str(&name),
                    None => self.out.push_str("undefined"),
                },
            };
        }
        match self.below(20) {
            0..=6 => match self.any_var() {
                Some((name, _)) => self.out.push_str(&name),
                None => self.number(),
            },
            7 | 8 => self.number(),
            9 => self.string(),
            10 if self.callbacks > 0 => {
                // `arguments` would be an early error in a class field or
                // static block.
                let parameter = self.pick(&["a", "b", "c", "this"]);
                self.out.push_str(parameter);
            }
            11 => self.object(),
            12 => self.iterable(),
            13 => self.callback(),
            14 => {
                let literal = self.pick(&[
                    "undefined", "null", "true", "({})", "[]", "(-0)", "Symbol()", "globalThis",
                ]);
                self.out.push_str(literal);
            }
            15 => {
                let ty = ALL_TYPES[self.below(ALL_TYPES.len())];
                let template = self.pick(kind(ty).make);
                self.wrapped(template, None);
            }
            16 => self.wrapped("new Proxy($O, $H)", None),
            17 => self.slot(b'b', None, &mut None),
            _ => self.primitive_object(),
        }
    }

    /// An object that runs code when it is converted to a primitive.
    fn primitive_object(&mut self) {
        let template = self.pick(&[
            "{valueOf() { $m; return $n; }}",
            "{[Symbol.toPrimitive](hint) { $m; return $n; }}",
            "{toString() { $m; return $s; }, valueOf: undefined}",
            "{toString() { $m; return $s; }}",
            "{valueOf() { $m; return {}; }, toString() { $m; return $n; }}",
            "{[Symbol.toPrimitive]() { $m; return $s; }}",
            "{valueOf() { $m; throw $a; }}",
            "{[Symbol.toPrimitive]: $f}",
        ]);
        self.wrapped(template, None);
    }

    fn number(&mut self) {
        if !self.shallow() && self.chance(15) {
            return self.wrapped("{valueOf() { $m; return $n; }}", None);
        }
        match self.below(8) {
            0..=2 => {
                // In parentheses, since `1.x` doesn't parse.
                let n = self.below(17);
                self.out.push_str(&format!("({n})"));
            }
            3 if !self.shallow() => match self.any_var() {
                Some((name, _)) => {
                    let form = self.pick(&[".length", ".length - 1", ".length + 1", ".size"]);
                    self.out.push('(');
                    self.out.push_str(&name);
                    self.out.push_str(form);
                    self.out.push(')');
                }
                None => self.out.push('1'),
            },
            _ => {
                let n = self.pick(NUMBERS);
                self.out.push('(');
                self.out.push_str(n);
                self.out.push(')');
            }
        }
    }

    fn string(&mut self) {
        if !self.shallow() {
            match self.below(10) {
                0 => {
                    if let Some(name) = self.var_of(Ty::Str) {
                        return self.out.push_str(&name);
                    }
                }
                1 => {
                    return self.wrapped("{toString() { $m; return $s; }}", None);
                }
                _ => {}
            }
        }
        let text = self.pick(STRINGS);
        self.out.push('(');
        self.out.push_str(text);
        self.out.push(')');
    }

    fn key(&mut self) {
        if !self.shallow() && self.chance(10) {
            return self.wrapped("{toString() { $m; return $s; }}", None);
        }
        if !self.shallow() && self.chance(10) {
            return self.string();
        }
        let key = self.pick(KEYS);
        self.out.push('(');
        self.out.push_str(key);
        self.out.push(')');
    }

    fn iterable(&mut self) {
        if self.shallow() {
            return self.out.push_str("[1, 2, 3]");
        }
        match self.below(12) {
            0 => self.wrapped("[$a, $a, $a]", None),
            1 => self.value_of(Ty::Arr),
            2 => self.value_of(Ty::Typed),
            3 => self.value_of(Ty::Set),
            4 => self.value_of(Ty::Map),
            5 => self.string(),
            6 => self.wrapped("{length: $n, 0: $a, get 1() { $m; return $a; }}", None),
            7 => {
                let template = self.pick(&[
                    "{length: 2 ** 32 - 1}",
                    "{length: 2 ** 53 - 1, 0: 1}",
                    "{length: -1}",
                    "{length: $n}",
                    "{length: {valueOf() { $m; return $n; }}}",
                ]);
                self.wrapped(template, None);
            }
            8 => self.wrapped(
                "{[Symbol.iterator]() { let i = 0; return {next() { $m; return {done: i++ > $i, value: $a}; }, return() { $m; return {}; }}; }}",
                None,
            ),
            9 => self.wrapped("{[Symbol.iterator]: $F}", None),
            10 => self.wrapped("(function* () { yield $a; $m; yield $a; })()", None),
            _ => self.wrapped("new Proxy([1, 2, 3], $H)", None),
        }
    }

    fn object(&mut self) {
        if self.shallow() {
            return self.out.push_str("{}");
        }
        match self.below(6) {
            0 => self.out.push_str("({})"),
            1 => self.wrapped("{get [$k]() { $m; return $a; }}", None),
            2 => self.primitive_object(),
            _ => {
                // An options bag: a few known option names, one maybe a getter.
                let count = 1 + self.below(3);
                self.out.push_str("({");
                for i in 0..count {
                    if i > 0 {
                        self.out.push_str(", ");
                    }
                    let key = self.pick(OPTION_KEYS);
                    if self.chance(25) {
                        self.out.push_str("get ");
                        self.out.push_str(key);
                        self.out.push_str("() { ");
                        self.depth += 1;
                        self.mutation();
                        self.out.push_str("; return ");
                        self.any();
                        self.depth -= 1;
                        self.out.push_str("; }");
                    } else {
                        self.out.push_str(key);
                        self.out.push_str(": ");
                        self.depth += 1;
                        if self.chance(50) {
                            self.string();
                        } else {
                            self.any();
                        }
                        self.depth -= 1;
                    }
                }
                self.out.push_str("})");
            }
        }
    }

    fn descriptor(&mut self) {
        let template = if self.shallow() {
            "{value: 1, configurable: true}"
        } else {
            self.pick(&[
                "{value: $a, writable: $t, enumerable: $t, configurable: $t}",
                "{get() { $m; return $a; }, set(x) { $m; }, configurable: $t}",
                "{get: $F}",
                "{value: $a}",
                "{get() { $m; return $a; }, enumerable: true}",
            ])
        };
        self.wrapped(template, None);
    }

    fn callback(&mut self) {
        if self.shallow() {
            return self.out.push_str("((a, b) => a)");
        }
        let template = self.pick(&[
            "(a, b, c) => { $m; return $a; }",
            "function (a, b, c) { $m; return $a; }",
            "(a, b) => $a",
            "function (a, b, c) { $m; $m; return a; }",
            "async (a) => { $m; await $a; return a; }",
            "function* (a) { $m; yield a; }",
            "(a, b, c) => { $m; throw $a; }",
            "function () { 'use strict'; $m; return this; }",
            "(...args) => { $m; return args.length; }",
            "function (a, b) { $m; return arguments; }",
            "(a, b, c) => { $e; return $a; }",
        ]);
        self.callbacks += 1;
        self.wrapped(template, None);
        self.callbacks -= 1;
    }

    fn comparator(&mut self) {
        if self.shallow() {
            return self.out.push_str("((a, b) => a - b)");
        }
        let template = self.pick(&[
            "(a, b) => { $m; return a - b; }",
            "(a, b) => b - a",
            "(a, b) => { $m; return $n; }",
            "(a, b) => { $m; return a < b ? -1 : 1; }",
            "() => NaN",
            "(a, b) => ({valueOf() { $m; return 1; }})",
            "undefined",
            "$F",
        ]);
        self.callbacks += 1;
        self.wrapped(template, None);
        self.callbacks -= 1;
    }

    fn handler(&mut self) {
        if self.shallow() {
            return self.out.push_str("{}");
        }
        let count = self.below(4);
        self.out.push_str("({");
        self.callbacks += 1;
        for i in 0..count {
            if i > 0 {
                self.out.push_str(", ");
            }
            let trap = self.pick(PROXY_TRAPS);
            self.depth += 1;
            self.expand(trap, None, &mut None);
            self.depth -= 1;
        }
        self.callbacks -= 1;
        self.out.push_str("})");
    }

    /// A statement that changes a variable in scope, in its own `try`.
    fn mutation(&mut self) {
        if self.shallow() {
            return self.out.push_str("try { v0.length = 0; } catch (e) {}");
        }
        self.out.push_str("try { ");
        if self.chance(8) {
            let template = self.pick(GLOBAL_CHANGES);
            self.expand(template, None, &mut None);
        } else if let Some((name, ty)) = self.any_var() {
            let template = self.pick(kind(ty).changes);
            self.expand(template, Some(&name), &mut None);
        }
        self.out.push_str("; } catch (e) {}");
    }

    /// A statement nested in another, in its own `try`.
    fn nested(&mut self) {
        if self.shallow() {
            return self.out.push_str("v0.sort()");
        }
        self.out.push_str("try { ");
        self.statement(false);
        self.out.push_str(" } catch (e) {}");
    }

    /// A regular expression pattern as a string expression.
    fn pattern(&mut self) {
        if !self.shallow() && self.chance(15) {
            let template = self.pick(&[
                "(($w) => '('.repeat($w) + 'a' + ')'.repeat($w))($N)",
                "(($w) => '(?:a|'.repeat($w) + 'b' + ')'.repeat($w))($N)",
                "(($w) => '[a-z]*'.repeat($w))($N)",
                "(($w) => '(?<n' + $w + '>a)\\\\k<n' + $w + '>')($i)",
                "(($w) => 'a{0,' + $w + '}')($n)",
            ]);
            let mut fresh = None;
            return self.expand(template, None, &mut fresh);
        }
        let mut text = String::new();
        self.pattern_text(&mut text, 0);
        self.out.push('\'');
        push_escaped(&mut self.out, &text);
        self.out.push('\'');
    }

    fn pattern_text(&mut self, text: &mut String, depth: u32) {
        let parts = 1 + self.below(4);
        for _ in 0..parts {
            let choice = if depth >= 3 { 0 } else { self.below(10) };
            match choice {
                0..=4 => text.push_str(self.pick(PATTERN_ATOMS)),
                5 | 6 => {
                    let open = self.pick(&[
                        "(", "(?:", "(?=", "(?!", "(?<=", "(?<!", "(?<n>", "(?i:", "(?-i:", "(?m:",
                    ]);
                    text.push_str(open);
                    self.pattern_text(text, depth + 1);
                    text.push(')');
                }
                7 => {
                    text.push('|');
                }
                _ => {
                    text.push('[');
                    if self.chance(30) {
                        text.push('^');
                    }
                    self.pattern_text(text, 3);
                    text.push(']');
                }
            }
            if self.chance(30) {
                text.push_str(self.pick(PATTERN_QUANTIFIERS));
            }
        }
    }

    /// Source text for `eval` or `Function`, as a string expression.
    fn eval_text(&mut self) {
        if self.shallow() {
            return self.out.push_str("'1'");
        }
        if self.chance(40) {
            let template = self.pick(&[
                "(($w) => '['.repeat($w) + ']'.repeat($w))($N)",
                "(($w) => '('.repeat($w) + '1' + ')'.repeat($w))($N)",
                "(($w) => '{'.repeat($w) + '}'.repeat($w))($N)",
                "(($w) => 'function f() {'.repeat($w) + '}'.repeat($w))($N)",
                "(($w) => 'a ? '.repeat($w) + 'b' + ' : c'.repeat($w))($N)",
                "(($w) => '-'.repeat($w) + '1')($N)",
                "(($w) => '!'.repeat($w) + '1')($N)",
                "(($w) => 'async () => '.repeat($w) + '1')($N)",
                "(($w) => '`${'.repeat($w) + '1' + '}`'.repeat($w))($N)",
                "(($w) => 'new '.repeat($w) + 'Object')($N)",
                "(($w) => 'x.'.repeat($w) + 'y')($N)",
                "(($w) => 'try {'.repeat($w) + '} finally {}'.repeat($w))($N)",
                "(($w) => 'if (1) '.repeat($w) + ';')($N)",
                "(($w) => 'with ({}) '.repeat($w) + ';')($N)",
                "(($w) => 'x => '.repeat($w) + 'x')($N)",
                "(($w) => '[...'.repeat($w) + '[]' + ']'.repeat($w))($N)",
                "(($w) => 'class extends (class {}) {'.repeat($w) + '}'.repeat($w))($N)",
                "(($w) => '1 + '.repeat($w) + '1')($N)",
                "(($w) => 'var a' + $w + ' = 1;')($N)",
                "(($w) => 'a'.repeat($w))($N)",
                "(($w) => '\\'' + 'x'.repeat($w) + '\\'')($N)",
                "(($w) => '/' + 'a'.repeat($w) + '/')($N)",
                "$s",
            ]);
            let mut fresh = None;
            return self.expand(template, None, &mut fresh);
        }
        // A generated statement, run where eval puts it.
        let mut inner = String::new();
        std::mem::swap(&mut inner, &mut self.out);
        self.depth += 1;
        self.statement(false);
        self.depth -= 1;
        std::mem::swap(&mut inner, &mut self.out);
        self.out.push('\'');
        push_escaped(&mut self.out, &inner);
        self.out.push('\'');
    }
}

/// Where the parenthesis that opens `text` closes.
fn closing_paren(text: &str) -> Option<usize> {
    let mut depth = 0usize;
    for (index, byte) in text.bytes().enumerate() {
        match byte {
            b'(' => depth += 1,
            b')' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => {}
        }
    }
    None
}

/// Appends `text` escaped for a single-quoted JavaScript string.
fn push_escaped(out: &mut String, text: &str) {
    for c in text.chars() {
        match c {
            '\'' => out.push_str("\\'"),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            '\0' => out.push_str("\\x00"),
            _ => out.push(c),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_bytes_give_the_same_program() {
        let data = b"\x01\x02\x03\xff\x10\x20\x30\x40\xff\x07";
        assert_eq!(program(data), program(data));
    }

    #[test]
    fn a_change_in_one_statement_leaves_the_others() {
        let a = program(b"\x05\x06\x07\xff\x22\x23\x24\x25\xff\x09\x10");
        let b = program(b"\x05\x06\x07\xff\x22\x99\x24\x25\xff\x09\x10");
        let lines_a: Vec<_> = a.lines().collect();
        let lines_b: Vec<_> = b.lines().collect();
        assert_eq!(lines_a.len(), lines_b.len());
        let differing = lines_a.iter().zip(&lines_b).filter(|(x, y)| x != y).count();
        assert!(differing <= 1, "{a}\n----\n{b}");
    }

    #[test]
    fn empty_input_gives_the_prelude() {
        let text = program(b"");
        assert_eq!(text.lines().count(), PRELUDE.len());
    }

    /// Pseudo-random inputs, with separators more often than chance.
    fn inputs(count: usize) -> impl Iterator<Item = Vec<u8>> {
        let mut state = 0x9E37_79B9_7F4A_7C15_u64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        (0..count).map(move |_| {
            let len = 8 + (next() % 800) as usize;
            (0..len)
                .map(|_| {
                    let r = next();
                    if r % 24 == 0 { SEPARATOR } else { (r >> 32) as u8 }
                })
                .collect()
        })
    }

    #[test]
    fn every_program_parses() {
        let mut failures = Vec::new();
        for data in inputs(3000) {
            let source = program(&data);
            let options = sandbolt::EvalOptions::default();
            if let Err(error) = sandbolt::CompiledScript::compile(&source, options) {
                let line = match &error {
                    sandbolt::EngineError::Thrown(exception) => {
                        exception.frames.first().map_or(0, |frame| frame.line)
                    }
                    _ => 0,
                };
                let text = source.lines().nth(line.saturating_sub(1) as usize).unwrap_or("");
                failures.push(format!("{error:?}\n{text}"));
            }
        }
        assert!(
            failures.is_empty(),
            "{} of 3000 programs failed to parse:\n{}",
            failures.len(),
            failures.join("\n\n")
        );
    }

    #[test]
    fn programs_stay_small() {
        let longest = inputs(3000).map(|data| program(&data).len()).max().unwrap();
        assert!(longest < 4 * SOFT_SIZE, "a program of {longest} bytes");
    }
}
