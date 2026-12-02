// The print and timer conventions follow Ekuma's d8 shell (0BSD).
(function (write, execute, exists, exit, fullShell, osName, shellPath, scheduler) {
  'use strict';
  const global = globalThis;
  const {apply} = Reflect;
  const {defineProperty, getOwnPropertyDescriptor} = Object;
  const description = Function.call.bind(getOwnPropertyDescriptor(Symbol.prototype, 'description').get);
  const push = Function.call.bind(Array.prototype.push);
  const shift = Function.call.bind(Array.prototype.shift);

  function line(out, args) {
    try {
      for (let i = 0; i < args.length; i++) {
        if (i) out(' ');
        const arg = args[i];
        out(`${typeof arg === 'symbol' ? description(arg) : arg}`);
      }
    } finally {
      out('\n');
    }
  }
  const discard = () => {};
  function print(...args) { line(write, args); }
  function printErr(...args) { line(discard, args); }
  defineProperty(global, 'print', {configurable: true, writable: true, value: print});

  if (!fullShell) return undefined;

  function timerQueue() {
    const tasks = [];
    let removed = 0;
    return {
      add(callback) {
        if (typeof callback !== 'function') return 0;
        push(tasks, callback);
        return removed + tasks.length;
      },
      clear(id) {
        if (typeof id !== 'number') return;
        const index = (id | 0) - removed - 1;
        if (index >= 0 && index < tasks.length) tasks[index] = null;
      },
      nextTask() {
        if (tasks.length === 0) return false;
        const callback = shift(tasks);
        removed++;
        if (callback) apply(callback, undefined, []);
        return true;
      },
    };
  }
  const queue = scheduler || timerQueue();
  global.setTimeout = function setTimeout(callback) { return queue.add(callback); };
  global.clearTimeout = function clearTimeout(id) { queue.clear(id); };
  global.quit = function quit(code = 0) {
    try { code |= 0; } catch { code = 0; }
    exit(code);
  };
  global.load = execute;
  global.d8 = {file: {execute, exists}, quit, test: {}};
  global.printErr = printErr;
  global.version = function version() { return '16.0.0 (candidate)'; };
  global.os = {};
  defineProperty(os, 'name', {value: osName, enumerable: true, configurable: true});
  defineProperty(os, 'd8Path', {value: shellPath, enumerable: true, configurable: true});
  const timers = new Map();
  const {Error} = global;
  const now = performance.now.bind(performance);
  function timerName(args) { return args.length ? `${args[0]}` : 'default'; }
  function logTimer(args, remove) {
    const name = timerName(args);
    if (!timers.has(name)) return;
    print(`${name}: ${now() - timers.get(name)} ms`);
    if (remove) timers.delete(name);
  }
  global.console = {
    log(...args) { line(write, args); },
    info(...args) { line(write, args); },
    debug(...args) { line(write, args); },
    warn(...args) { line(write, args); },
    error(...args) { line(discard, args); },
    assert(...args) {
      if (args[0]) return;
      line(write, args);
      throw new Error('console.assert failed');
    },
    time(...args) { const name = timerName(args); if (!timers.has(name)) timers.set(name, now()); },
    timeLog(...args) { logTimer(args, false); },
    timeEnd(...args) { logTimer(args, true); },
    timeStamp(...args) { timerName(args); },
    trace() { printErr(new Error().stack); },
  };
  defineProperty(console, Symbol.toStringTag, {value: 'console', configurable: true});
  global[Symbol.toStringTag] = 'global';
  global.onerror = null;

  return queue;
})(__v8_write, __v8_execute, __v8_exists, __v8_exit, __v8_full_shell, __v8_os, __v8_path, __v8_scheduler)
