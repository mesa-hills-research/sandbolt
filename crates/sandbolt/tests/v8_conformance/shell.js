// The print and timer conventions follow Ekuma's d8 shell (0BSD).
(function (write, execute, exists, readBytes, exit, terminate, terminateNow, fullShell, findReporter, canAccess, microtasks, osName, shellPath, scheduler) {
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

  const {Error, TypeError, Uint8Array} = global;
  const now = performance.now.bind(performance);
  function timerQueue() {
    const tasks = [];
    let removed = 0;
    return {
      clock: now,
      marks: new Map(),
      domNodes: new WeakSet(),
      add(callback, report) {
        if (typeof callback !== 'function') return 0;
        push(tasks, [callback, report]);
        return removed + tasks.length;
      },
      clear(id) {
        if (typeof id !== 'number') return;
        const index = (id | 0) - removed - 1;
        if (index >= 0 && index < tasks.length) tasks[index] = null;
      },
      hasTasks() {
        for (let i = 0; i < tasks.length; i++) if (tasks[i] !== null) return true;
        return false;
      },
      nextTask() {
        if (tasks.length === 0) return false;
        const task = shift(tasks);
        removed++;
        if (task) {
          const [callback, report] = task;
          try { apply(callback, undefined, []); }
          catch (error) { report(error); throw error; }
        }
        return true;
      },
    };
  }
  const queue = scheduler || timerQueue();
  function reportException(error) {
    try {
      const handler = global.onerror;
      if (typeof handler === 'function') apply(handler, global, [`Uncaught ${error}`, undefined, 0, 0, error]);
    } catch (_) {}
  }
  if (microtasks) {
    const enqueue = global.queueMicrotask;
    global.queueMicrotask = function queueMicrotask(callback) {
      if (typeof callback !== 'function') return enqueue(callback);
      const report = findReporter(callback) || reportException;
      return enqueue(() => {
        try { apply(callback, undefined, []); }
        catch (error) { report(error); }
      });
    };
  } else {
    delete global.queueMicrotask;
  }
  global.setTimeout = function setTimeout(callback) { return queue.add(callback, reportException); };
  global.clearTimeout = function clearTimeout(id) { queue.clear(id); };
  global.quit = function quit(code = 0) {
    try { code |= 0; } catch { code = 0; }
    exit(code);
  };
  global.load = execute;
  global.d8 = {file: {execute, exists}, quit, terminate, terminateNow, test: {}};
  const markNode = WeakSet.prototype.add.bind(queue.domNodes);
  const isNode = WeakSet.prototype.has.bind(queue.domNodes);
  function EventTarget() { return this; }
  function nodeConstructor(parent, name) {
    function ctor() {
      if (new.target) markNode(this);
      return this;
    }
    defineProperty(ctor, 'name', {value: name});
    Object.setPrototypeOf(ctor.prototype, parent.prototype);
    return ctor;
  }
  const Node = nodeConstructor(EventTarget, '');
  defineProperty(Node.prototype, 'nodeType', {
    get() {
      if (!isNode(this)) throw new TypeError('Illegal invocation');
      return 1;
    },
    enumerable: true,
    configurable: true,
  });
  const Element = nodeConstructor(Node, '');
  const HTMLElement = nodeConstructor(Element, '');
  d8.dom = {EventTarget, Div: nodeConstructor(HTMLElement, 'Div')};
  const charCodeAt = Function.call.bind(String.prototype.charCodeAt);
  const bufferOf = Function.call.bind(getOwnPropertyDescriptor(Object.getPrototypeOf(Uint8Array.prototype), 'buffer').get);
  global.readbuffer = function readbuffer(name = undefined) {
    const raw = readBytes(`${name}`);
    const view = new Uint8Array(raw.length);
    for (let i = 0; i < raw.length; i++) view[i] = charCodeAt(raw, i);
    return bufferOf(view);
  };
  global.printErr = printErr;
  global.version = function version() {
    if (!canAccess(this)) throw new TypeError('no access');
    return '16.0.0 (candidate)';
  };
  global.os = {};
  defineProperty(os, 'name', {value: osName, enumerable: true, configurable: true});
  defineProperty(os, 'd8Path', {value: shellPath, enumerable: true, configurable: true});
  const timers = new Map();
  const {clock, marks} = queue;
  function performanceEntry(entryType, name, startTime, duration) {
    const result = {};
    for (const [key, value] of Object.entries({entryType, name, startTime, duration})) {
      defineProperty(result, key, {value, enumerable: true, configurable: true});
    }
    return result;
  }
  function markTime(name) {
    if (!marks.has(name)) throw new Error('Invalid mark name');
    return marks.get(name);
  }
  performance.mark = function mark(name = undefined) {
    if (typeof name !== 'string') throw new Error("Invalid 'name' argument");
    const timestamp = clock();
    marks.set(name, timestamp);
    return performanceEntry('mark', name, timestamp, 0);
  };
  performance.measure = function measure(name = undefined, startMark, endMark) {
    if (typeof name !== 'string') throw new Error("Invalid 'name' argument");
    let start = 0;
    let end = clock();
    if (typeof startMark === 'string') {
      start = markTime(startMark);
      if (arguments.length === 3) {
        if (typeof endMark !== 'string') throw new Error("Expect string as end mark.");
        end = markTime(endMark);
      }
    } else if (startMark !== undefined) {
      if (startMark === null || (typeof startMark !== 'object' && typeof startMark !== 'function')) {
        throw new Error("Invalid 'startMark' argument: Not an Object");
      }
      if (arguments.length > 2) throw new Error('Too many arguments');
      start = startMark.startTime;
      if (typeof start !== 'number') throw new Error("Invalid 'startMark' argument: No numeric 'startTime' field");
    }
    return performanceEntry('measure', name, start, end - start);
  };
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
    profile() {},
  };
  defineProperty(console, Symbol.toStringTag, {value: 'console', configurable: true});
  global[Symbol.toStringTag] = 'global';
  global.onerror = null;

  return {queue, reportException};
})(__v8_write, __v8_execute, __v8_exists, __v8_read_bytes, __v8_exit, __v8_terminate, __v8_terminate_now, __v8_full_shell,
   __v8_find_reporter, __v8_access, __v8_microtasks, __v8_os, __v8_path, __v8_scheduler)
