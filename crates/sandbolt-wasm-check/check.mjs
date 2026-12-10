// Runs scripts in Sandbolt built for wasm32-unknown-unknown, with a clock
// this script controls, and checks what they see. Each check gets a fresh
// instance, so a trap in one doesn't leave the next with a held lock.
//
//     node check.mjs path/to/sandbolt_wasm_check.wasm

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

const START = 1_700_000_000_000;
const module = await WebAssembly.compile(readFileSync(process.argv[2]));
const encoder = new TextEncoder();
const decoder = new TextDecoder();

/**
 * A fresh instance whose clock starts at `start` and moves with `advance`,
 * and by `clock.step` milliseconds each time the engine reads its monotonic
 * time.
 */
function instance(start = START) {
  const clock = { wall: start, monotonic: 0, step: 0 };
  const { exports: wasm } = new WebAssembly.Instance(module, {
    host: {
      wall_ms: () => clock.wall,
      monotonic_ms: () => {
        clock.monotonic += clock.step;
        return clock.monotonic;
      },
    },
  });
  const output = () =>
    decoder.decode(new Uint8Array(wasm.memory.buffer, wasm.output_ptr(), wasm.output_len()));
  const ok = (status, what) => {
    if (status !== 0) throw new Error(`${what}: ${output()}`);
    return output();
  };
  return {
    wasm,
    clock,
    output,
    start: (seed = 1n) => ok(wasm.start(seed, 1), "start"),
    startHashed: (how, seed = 0n) => ok(wasm.start_hashed(how, seed), "start_hashed"),
    hashSeed: () => BigInt.asUintN(64, wasm.hash_seed()),
    run: (source) => {
      const bytes = encoder.encode(source);
      const at = wasm.input(bytes.length);
      new Uint8Array(wasm.memory.buffer, at, bytes.length).set(bytes);
      return ok(wasm.eval(), source);
    },
    jobs: () => ok(wasm.run_jobs(), "run_jobs"),
    advance: (ms) => {
      clock.wall += ms;
      clock.monotonic += ms;
    },
  };
}

const checks = [];
const check = (name, body) => checks.push([name, body]);

check("an engine needs the host's clock here", () => {
  const { wasm, output } = instance();
  assert.equal(wasm.start(1n, 0), 1);
  assert.match(output(), /no system clock.*EngineBuilder::clock/);
});

check("dates read the host's wall time", () => {
  const { start, run, advance } = instance();
  start();
  assert.equal(run("Date.now()"), String(START));
  assert.equal(run("new Date().toISOString()"), "2023-11-14T22:13:20.000Z");
  advance(1500);
  assert.equal(run("Date.now()"), String(START + 1500));
  assert.equal(run("Temporal.Now.instant().epochMilliseconds"), String(START + 1500));
});

check("a wall time before the epoch reads as the epoch", () => {
  for (const wall of [-1, -1e15, NaN]) {
    const { start, run } = instance(wall);
    start();
    assert.equal(run("Date.now()"), "0", String(wall));
  }
});

check("the time zone is UTC unless the host sets one", () => {
  const { start, run } = instance();
  start();
  assert.equal(run("new Date(0).getTimezoneOffset()"), "0");
});

check("performance measures on the host's monotonic time", () => {
  const { start, run, advance } = instance();
  advance(40);
  start();
  assert.equal(run("performance.timeOrigin"), String(START + 40));
  assert.equal(run("performance.now()"), "0");
  advance(250);
  assert.equal(run("performance.now()"), "250");
});

check("Atomics.waitAsync times out on the host's clock", () => {
  const { start, run, jobs, advance } = instance();
  start();
  run(`globalThis.cells = new Int32Array(new SharedArrayBuffer(8));
       globalThis.results = [];
       Atomics.waitAsync(cells, 0, 0, 50).value.then((r) => results.push(r));
       Atomics.waitAsync(cells, 1, 0).value.then((r) => results.push(r));`);
  jobs();
  advance(49);
  jobs();
  assert.equal(run("results.join()"), "");
  advance(1);
  jobs();
  assert.equal(run("results.join()"), "timed-out");
  assert.equal(run("Atomics.notify(cells, 1)"), "1");
  jobs();
  assert.equal(run("results.join()"), "timed-out,ok");
});

check("Atomics.wait never blocks here", () => {
  const { wasm, start, run } = instance();
  start();
  assert.equal(wasm.set_can_block(1), 0);
  const wait = "Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 10)";
  assert.equal(run(`try { ${wait} } catch (e) { e.name }`), "TypeError");
});

check("Math.random repeats from a seed", () => {
  const draw = (seed) => {
    const { start, run } = instance();
    start(seed);
    return run("[Math.random(), Math.random(), Math.random()].join()");
  };
  const first = draw(42n);
  assert.equal(draw(42n), first);
  assert.notEqual(draw(43n), first);
  for (const n of first.split(",").map(Number)) assert.ok(n >= 0 && n < 1, first);
});

check("the hash seed comes from the host's generator, drawn once as the engine starts", () => {
  const drawn = (seed) => {
    const { startHashed, hashSeed, run } = instance();
    assert.equal(startHashed(2, seed), "1");
    assert.equal(hashSeed(), seed);
    assert.equal(run("new Map([['a', 1], ['b', 2]]).get('b')"), "2");
    return run("Math.random()");
  };
  assert.notEqual(drawn(0x1234n), drawn(0x5678n));
});

check("a hash seed the host sets wins over its generator", () => {
  const { startHashed, hashSeed, run } = instance();
  assert.equal(startHashed(1, 0xfeedn), "0");
  assert.equal(hashSeed(), 0xfeedn);
  assert.equal(run("Object.keys({ b: 1, a: 2, 1: 3 }).join()"), "1,b,a");
});

check("without a hash seed or a generator the hash seed is fixed", () => {
  const fixed = (start) => {
    const { hashSeed, ...engine } = instance();
    start(engine);
    return hashSeed();
  };
  const neither = fixed(({ startHashed }) => startHashed(0));
  assert.equal(fixed(({ startHashed }) => startHashed(0)), neither);
  // A Math.random seed never seeds hashing.
  assert.equal(fixed(({ start }) => start(42n)), neither);
  assert.equal(fixed(({ start }) => start(43n)), neither);
});

check("a deadline on the host's clock ends a loop", () => {
  const { wasm, clock, start, run, advance } = instance();
  start();
  assert.equal(wasm.set_deadline(100), 0);
  advance(99);
  assert.equal(run("1 + 1"), "2");
  clock.step = 1;
  assert.throws(() => run("for (;;) {}"), /DeadlineExceeded/);
  // The deadline stands for later calls.
  assert.throws(() => run("1 + 1"), /DeadlineExceeded/);
});

/** Runs `body` and says whether it finished or threw a RangeError. */
function outcome(body) {
  const { start, run } = instance();
  start();
  return run(`try { ${body}; 'finished' } catch (e) { e instanceof RangeError ? 'RangeError' : 'threw ' + e }`);
}
const nested = (open, middle, close, n) => open.repeat(n) + middle + close.repeat(n);

check("ordinary code nests well within the stack in any build", () => {
  const { start, run, jobs } = instance();
  start();
  assert.equal(run("1" + "+1".repeat(30)), "31");
  assert.equal(run("var b = 'b'; 'a'" + "+b".repeat(39)), "a" + "b".repeat(39));
  const branches = Array.from({ length: 30 }, (_, i) => ` else if (n == ${i}) r = ${i};`);
  assert.equal(run(`var n = 29, r; if (n < 0) r = -1;${branches.join("")} r`), "29");
  assert.equal(run(nested("{", "var depth = 24;", "}", 24) + " depth"), "24");
  assert.equal(run(`JSON.stringify(${nested("{a:", "24", "}", 24)}).length`), "146");
  run("var settled; Promise.resolve(0)" + ".then(x => x + 1)".repeat(25) + ".then(x => { settled = x })");
  jobs();
  assert.equal(run("settled"), "25");
});

check("nesting past what the stack holds throws a RangeError", () => {
  const deep = "'('.repeat(5000) + '1' + ')'.repeat(5000)";
  const callbacks = (parse) => `function f(n) { return n ? [0].map(() => f(n - 1))[0] : ${parse} } f(63)`;
  for (const body of [
    "eval('x=' + 'class extends '.repeat(3000) + 'Object' + '{}'.repeat(3000))",
    `eval('x=' + ${deep})`,
    "var o = { get x() { return this.x } }; o.x",
    "function f() { return [0].map(f) } f()",
    callbacks(`eval('x=' + ${deep})`),
    callbacks(`new Function('return ' + ${deep})()`),
  ]) {
    assert.equal(outcome(body), "RangeError", body);
  }
});

const optimized = instance().wasm.optimized() === 1;
if (optimized) {
  check("an optimized build nests to the depth limit, as native builds do", () => {
    const blocks = (n) => outcome(`eval(${JSON.stringify(nested("{", "", "}", n))})`);
    assert.equal(blocks(512), "finished");
    assert.equal(blocks(513), "RangeError");
    const parens = (n) => outcome(`eval('x=' + '('.repeat(${n}) + '1' + ')'.repeat(${n}))`);
    assert.equal(parens(509), "finished");
    assert.equal(parens(510), "RangeError");
  });
}

const intl = instance().wasm.has_intl() === 1;
if (intl) {
  check("Intl formats the host's time", () => {
    const { start, run } = instance();
    start();
    const format = "new Intl.DateTimeFormat('en-US', { timeZone: 'UTC', dateStyle: 'medium' })";
    assert.equal(run(`${format}.format()`), "Nov 14, 2023");
  });
}

let failed = 0;
for (const [name, body] of checks) {
  try {
    body();
    console.log(`ok    ${name}`);
  } catch (error) {
    failed += 1;
    console.log(`FAIL  ${name}\n      ${error.message}`);
  }
}
console.log(
  `${checks.length - failed} passed, ${failed} failed, Intl ${intl ? "on" : "off"}, ${optimized ? "optimized" : "unoptimized"}`,
);
process.exitCode = failed === 0 ? 0 : 1;
