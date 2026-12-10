"""Turns Test262 tests into a Fuzzilli corpus.

usage: python3 -I seeds.py --fuzziltool PATH --test262 DIR [--sample N] [--jobs N] OUT

Each test gets its harness files prepended, with assert's functions
emptied so a failed assertion doesn't end the program, and a small $262.
Tests that are modules, raw, negative or need agents are left out.
FuzzILTool --compile turns each file into OUT/<name>.fzil, which Fuzzilli
imports with --importCorpus=OUT. The test's .js stays beside it.
"""

import argparse
import os
import random
import re
import subprocess
import sys
import time
from concurrent.futures import ThreadPoolExecutor

PRELUDE = """
function assert(mustBeTrue, message) {}
assert.sameValue = function (actual, expected, message) {};
assert.notSameValue = function (actual, unexpected, message) {};
assert.throws = function (errorConstructor, run, message) { try { run(); } catch (e) {} };
assert.compareArray = function (actual, expected, message) {};
assert.deepEqual = function (actual, expected, message) {};
var $262 = {
  global: globalThis,
  gc: function () {},
  evalScript: function (source) { return (0, eval)(source); },
  detachArrayBuffer: function (buffer) { buffer.transfer(); },
  createRealm: function () { throw new Test262Error("no realms"); },
  agent: {},
};
"""

FRONT_MATTER = re.compile(r"/\*---(.*?)---\*/", re.S)
LEFT_OUT = {"module", "raw", "CanBlockIsTrue", "CanBlockIsFalse"}


def listed(meta, name):
    """The items of a YAML list in the front matter, inline or in lines."""
    m = re.search(r"^\s*" + name + r":\s*\[(.*?)\]", meta, re.M)
    if m:
        return [x.strip() for x in m.group(1).split(",") if x.strip()]
    m = re.search(r"^\s*" + name + r":\s*\n((?:\s+-\s+.*\n)+)", meta, re.M)
    if m:
        return [line.strip()[1:].strip() for line in m.group(1).splitlines()]
    return []


def prepare(test262, out, sample, seed):
    """Writes each test with its harness to OUT and returns their paths."""
    tests = []
    for top, _, files in os.walk(os.path.join(test262, "test")):
        tests += [os.path.join(top, f) for f in files if f.endswith(".js") and "_FIXTURE" not in f]
    tests.sort()
    if sample:
        random.Random(seed).shuffle(tests)
    harness = {}
    written = []
    for path in tests:
        if sample and len(written) >= sample:
            break
        with open(path, encoding="utf-8", errors="replace") as f:
            source = f.read()
        m = FRONT_MATTER.search(source)
        meta = m.group(1) if m else ""
        flags = set(listed(meta, "flags"))
        if "negative:" in meta or flags & LEFT_OUT:
            continue
        includes = ["sta.js"] + [i for i in listed(meta, "includes") if i != "assert.js"]
        if "async" in flags:
            includes.append("doneprintHandle.js")
        parts = ['"use strict";' if "onlyStrict" in flags else "", PRELUDE]
        for name in includes:
            if name not in harness:
                try:
                    with open(os.path.join(test262, "harness", name), encoding="utf-8") as f:
                        harness[name] = f.read()
                except OSError:
                    harness[name] = None
            parts.append(harness[name])
        if None in parts:
            continue
        parts.append(source)
        name = os.path.relpath(path, os.path.join(test262, "test")).replace("/", "__")
        target = os.path.join(out, name)
        with open(target, "w", encoding="utf-8") as f:
            f.write("\n".join(parts))
        written.append(target)
    return written


def compile_one(fuzziltool, path):
    try:
        done = subprocess.run(
            [fuzziltool, "--compile", path],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            timeout=120,
        )
    except subprocess.TimeoutExpired:
        return False
    return done.returncode == 0 and os.path.exists(path[:-3] + ".fzil")


def main():
    parser = argparse.ArgumentParser(description="Turns Test262 tests into a Fuzzilli corpus.")
    parser.add_argument("--fuzziltool", required=True)
    parser.add_argument("--test262", required=True)
    parser.add_argument("--sample", type=int, default=0, help="only this many tests, picked at random")
    parser.add_argument("--seed", type=int, default=1)
    parser.add_argument("--jobs", type=int, default=os.cpu_count())
    parser.add_argument("out")
    args = parser.parse_args()
    os.makedirs(args.out, exist_ok=True)
    started = time.monotonic()
    files = prepare(args.test262, args.out, args.sample, args.seed)
    with ThreadPoolExecutor(args.jobs) as pool:
        compiled = sum(pool.map(lambda path: compile_one(args.fuzziltool, path), files))
    took = time.monotonic() - started
    print(f"seeds.py: compiled {compiled} of {len(files)} tests in {took:.0f} s")
    return 0 if compiled else 1


sys.exit(main())
