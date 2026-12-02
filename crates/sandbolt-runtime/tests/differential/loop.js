// Random numeric loops. Each draw is a program whose function `f` runs loops
// over numbers, arrays and objects, and is called with several argument sets.
// Integer overflow, NaN, -0, holes, typed arrays, strings, getters, proxies
// and valueOf make the loop's operations leave their fast forms part way.
// `cnt` counts getter, setter and valueOf calls, so a call made twice or
// skipped changes the result.

const loopInts = ['0', '1', '2', '3', '7', '31', '32', '255', '65535', '1073741823', '2147483647',
    '(-1)', '(-2147483648)', '2147483632', '(-2147483647)', '1073741824', '65536', '(-7)'];
const loopFloats = ['0.5', '(-0.5)', '(-0)', '1.5', '2.5', '0.1', '1e-310', '9007199254740992',
    '9007199254740994', '1.7976931348623157e308', '4294967295', '4294967296', '(-4294967296)',
    '2147483648', 'NaN', 'Infinity', '(-Infinity)', '1e21', '3.000000000000001', '(0 / 0)', '(-2147483649)'];
const loopOdd = ['"7"', '"x"', '""', '" 12 "', 'true', 'false', 'null', 'undefined', '[2]', '"0x10"',
    '{ valueOf() { cnt.n++; return 3; } }', '{ valueOf() { cnt.n++; return "4"; } }', '1n',
    '{ valueOf() { throw new EvalError("v"); } }', 'Symbol.iterator', '"-0"'];
const loopScalar = () => {
    const r = int(10);
    return pick(r < 5 ? loopInts : r < 8 ? loopFloats : loopOdd);
};
const loopList = (n, gen) => Array.from({length: n}, gen).join(', ');
const loopHelpers = `const cnt = { n: 0, s: 0 };
function h(v) { return v * 2 + 1; }
function withAccessor(r) {
    Object.defineProperty(r, r.length >> 1, { get() { cnt.n++; return cnt.n * 2; },
        set(v) { cnt.s = (cnt.s * 31 + (typeof v === 'number' ? v : 7)) | 0; }, configurable: true });
    return r;
}
function withHoleGetters(r) {
    const p = Object.create(Array.prototype);
    for (let k = 0; k < r.length; k += 2) Object.defineProperty(p, k, { get() { cnt.n++; return -k; } });
    return Object.setPrototypeOf(r, p);
}
// Engines limit string lengths differently, so a program that reaches its
// engine's limit stops there.
function limit(e) {
    return e instanceof Error && /string length|string too long|out of memory/i.test(e.message);
}
function dump(v) {
    if (v === null || (typeof v !== 'object' && typeof v !== 'function')) return scalar(v);
    const out = [];
    const n = Math.min(v.length >>> 0, 64);
    for (let k = 0; k < n; k++) out.push(Object.prototype.hasOwnProperty.call(v, k) ? scalar(v[k]) : '<hole>');
    return '[' + out.join(',') + ']';
}
`;

function loopArray() {
    const n = int(13);
    const ints = () => loopList(n, () => pick(loopInts));
    switch (int(19)) {
    case 0: case 1: case 2: case 15: case 16: case 17: case 18: return '[' + ints() + ']';
    case 3: return '[' + loopList(n, () => pick(loopFloats)) + ']';
    case 4: return '[' + loopList(n, loopScalar) + ']';
    case 5: return '[' + loopList(n, () => int(3) ? pick(loopInts) : '') + ', 1]';
    case 6: return 'new ' + pick(['Int32', 'Float64', 'Uint8Clamped', 'Uint32', 'Float32', 'Int8', 'Uint16', 'Float16'])
        + 'Array([' + ints() + '])';
    case 7: return 'Object.freeze([' + ints() + '])';
    case 8: return '"' + 'abcdefghijkl'.slice(0, n) + '"';
    case 9: return 'withAccessor([' + ints() + '])';
    case 10: return 'withHoleGetters([' + loopList(n, () => int(2) ? pick(loopInts) : '') + ', 1])';
    // An array whose length alone is read-only is left out: after a warm-up call, Node's
    // optimized stores grow it past its length.
    case 11: return 'Object.seal([' + ints() + '])';
    case 12: return pick(['null', 'undefined', '{ 0: 1, 1: 2.5, length: 2 }', '7']);
    case 13: return 'new Array(' + n + ')';
    default: return '[' + loopList(n, () => pick(loopFloats.concat(loopInts))) + ']';
    }
}

function loopObject() {
    switch (int(13)) {
    case 0: case 1: case 10: case 11: case 12: return '{ p: ' + pick(loopInts) + ', q: ' + pick(loopFloats) + ' }';
    case 2: return '{ p: ' + loopScalar() + ', q: ' + pick(loopInts) + ' }';
    case 3: return '{ get p() { return ++cnt.n; }, q: ' + pick(loopInts) + ' }';
    case 4: return 'Object.create({ get q() { cnt.n++; return ' + pick(loopFloats) + '; } }, { p: { value: '
        + pick(loopInts) + ', writable: true } })';
    case 5: return 'new Proxy({ p: 1, q: 2 }, { get(t, k) { cnt.n++; return k === "p" ? ' + pick(loopInts)
        + ' : t[k]; } })';
    case 6: return '{ get p() { if (++cnt.n > ' + int(40) + ') throw new TypeError("p"); return cnt.n; }, q: 0.5 }';
    case 7: return pick(['null', '5', '"str"', 'undefined', '[1, 2]']);
    case 8: return 'Object.freeze({ p: ' + pick(loopInts) + ', q: ' + pick(loopFloats) + ' })';
    default: return '{ q: ' + pick(loopInts) + ', p: ' + pick(loopFloats) + ', r: 1 }';
    }
}

function loopProgram() {
    const strict = int(2) === 0;
    // The slot tier takes functions whose locals are vars, and loops whose
    // counters are vars, so most programs use them.
    const declare = int(7) ? 'var' : 'let';
    const scalars = ['x', 'y', 'z', 'w', 'a', 'b'];
    const index = loops => {
        const v = loops.length ? pick(loops) : 'x';
        return pick([v, v, v, '(' + v + ' & 7)', '(' + v + ' + 1)', '(' + v + ' - 1)', String(int(10)), '(-1)',
            '(' + v + ' * 0.5)', '(xs.length - 1)', '(' + v + ' % 3)', '(x | 0)', '(' + v + ' >> 1)', '"1"',
            '(' + v + ' + 4294967295)', '(-0)']);
    };
    function expr(d, loops, pure) {
        const leaf = () => {
            switch (int(13)) {
            case 0: case 1: case 2: return pick(loops.length && int(2) ? loops : scalars);
            case 3: return pick(loopInts);
            case 4: return pick(loopFloats);
            case 5: case 6: return 'xs[' + index(loops) + ']';
            case 7: return pick(['o.p', 'o.q', 'o.p', 'o.length']);
            case 8: return pick(['c0', 'c1', 'cnt.n', 'late']);
            case 9: return pick(['$g0', '$g1']);
            case 10: return pick(['xs.length', 'xs.length', 'this.p']);
            default: return pick(scalars);
            }
        };
        if (d <= 0) return leaf();
        switch (int(pure ? 15 : 16)) {
        case 0: case 1: case 2: case 3: case 4:
            return '(' + expr(d - 1, loops, pure) + ' ' + pick(['+', '+', '-', '*', '/', '%', '&', '|', '^', '<<', '>>', '>>>'])
                + ' ' + expr(d - 1, loops, pure) + ')';
        case 5: return '(' + expr(d - 1, loops, pure) + ' ' + pick(['<', '<=', '>', '>=', '==', '!=', '===', '!=='])
            + ' ' + expr(d - 1, loops, pure) + ')';
        // The space keeps `-` and `-x` from reading as a decrement.
        case 6: return pick(['-', '+', '~', '!']) + ' ' + expr(d - 1, loops, pure);
        case 7: return '(' + expr(d - 1, loops, pure) + ' ? ' + expr(d - 1, loops, pure) + ' : '
            + expr(d - 1, loops, pure) + ')';
        case 8: return '(' + expr(d - 1, loops, pure) + ' + ' + pick(loopInts) + ')';
        case 9: return '(' + expr(d - 1, loops, pure) + ' | 0)';
        case 15: return pick(['h(', 'Math.imul(' + expr(0, loops, pure) + ', ', 'Math.abs(', 'Math.floor(', 'Math.max(x, '])
            + expr(d - 1, loops, pure) + ')';
        default: return leaf();
        }
    }
    const cond = (loops, pure) => int(3) ? expr(1, loops, pure) : '(' + pick(loops.length ? loops : scalars) + ' '
        + pick(['<', '>', '===', '>=']) + ' ' + pick(loopInts.slice(0, 9)) + ')';
    const target = () => pick(['x', 'y', 'z', 'w', 'x', 'y', 'a', 'b']);
    let labels = 0;
    function block(n, depth, loops, labelled, indent, pure) {
        let s = '';
        for (let k = 0; k < n; k++) s += stmt(depth, loops, labelled, indent, pure);
        return s;
    }
    // A call costs the tier an exit and an entry, so it takes a loop with
    // calls only when the body is long.
    function longBody(depth, loops, labelled, indent) {
        const n = 16 + int(12);
        const at = int(n);
        let s = '';
        for (let k = 0; k < n; k++) {
            s += k === at ? indent + target() + ' = ' + pick(['h', 'Math.imul.bind(null, 3)', 'Math.trunc', 'Math.abs'])
                + '(' + expr(1, loops, true) + ');\n' : stmt(depth, loops, labelled, indent, true);
        }
        return s;
    }
    function loop(depth, loops, labelled, indent) {
        const v = loops.length === 0 ? 'i' : 'j';
        const lim = loops.length === 0 ? pick(['0', '1', '2', '3', '5', '8', '16', '17', '31', '64', '100', '257'])
            : pick(['0', '1', '2', '3', '4', '7', '10']);
        const label = int(3) === 0 ? 'L' + labels++ : null;
        const inner = loops.concat([v]);
        const lab = label ? labelled.concat([label]) : labelled;
        const kind = int(10);
        const pure = kind < 6;
        const body = kind === 6 ? longBody(depth + 1, inner, lab, indent + '    ')
            : block(1 + int(5), depth + 1, inner, lab, indent + '    ', pure);
        const extra = int(4) === 0 ? ' && ' + cond(inner, pure) : '';
        const head = label ? label + ': ' : '';
        const c = loops.length === 0 ? 'k' : 'm';
        switch (int(16)) {
        case 0: case 1: case 2: case 3: case 4: case 5: case 6: case 7:
            return indent + head + 'for (var ' + v + ' = 0; ' + v + ' < ' + lim + extra + '; '
                + v + pick(['++', '++', ' += 2', ' = ' + v + ' + 1']) + ') {\n' + body + indent + '}\n';
        case 8: case 9:
            return indent + head + 'for (var ' + v + ' = ' + lim + '; ' + v + ' > 0' + extra + '; ' + v + '--) {\n'
                + body + indent + '}\n';
        case 10: case 11:
            return indent + c + ' = 0;\n' + indent + head + 'while (' + c + '++ < ' + lim + extra + ') {\n' + indent
                + '    var ' + v + ' = ' + c + ';\n' + body + indent + '}\n';
        case 12: case 13:
            return indent + c + ' = 0;\n' + indent + head + 'do {\n' + indent + '    var ' + v + ' = ' + c + ';\n' + body
                + indent + '} while (++' + c + ' < ' + lim + extra + ');\n';
        case 14:
            return indent + head + 'for (var ' + v + ' = 0; ' + v + ' !== ' + lim + '; ' + v + '++) {\n' + body + indent + '}\n';
        default:
            return indent + head + 'for (let ' + v + ' = 0; ' + v + ' < ' + lim + extra + '; ' + v + '++) {\n' + body
                + indent + '}\n';
        }
    }
    function stmt(depth, loops, labelled, indent, pure) {
        const r = int(pure ? 18 : 25);
        if (depth < 2 && int(8) === 0) return loop(depth, loops, labelled, indent);
        switch (r) {
        case 0: case 1: case 2: case 3:
            return indent + target() + ' ' + pick(['=', '+=', '-=', '*=', '|=', '^=', '>>>=', '=', '+=']) + ' '
                + expr(1 + int(2), loops, pure) + ';\n';
        case 4: return indent + (int(2) ? pick(['++', '--']) + target() : target() + pick(['++', '--'])) + ';\n';
        case 5: case 6: return indent + 'xs[' + index(loops) + '] ' + pick(['=', '=', '+=', '|=']) + ' '
            + expr(1, loops, pure) + ';\n';
        case 7: return indent + 'xs[' + index(loops) + ']++;\n';
        case 8: return indent + target() + ' = xs[' + index(loops) + '] ' + pick(['+', '*', '-', '|']) + ' '
            + expr(0, loops, pure) + ';\n';
        case 9: case 10:
            return indent + 'if (' + cond(loops, pure) + ') {\n'
                + block(1 + int(2), depth + 1, loops, labelled, indent + '    ', pure)
                + indent + '} else {\n' + block(int(2), depth + 1, loops, labelled, indent + '    ', pure) + indent + '}\n';
        case 11:
            if (!loops.length) break;
            return indent + 'if (' + cond(loops, pure) + ') ' + pick(['break', 'continue']) + (labelled.length && int(2)
                ? ' ' + pick(labelled) : '') + ';\n';
        case 12: return indent + target() + ' = ' + target() + ' + ' + pick(loopInts) + ' * ' + pick(loopInts) + ';\n';
        case 13: return indent + target() + ' = (' + target() + ' + ' + pick(loopFloats) + ') ' + pick(['%', '/', '-'])
            + ' ' + expr(0, loops, pure) + ';\n';
        case 14: return indent + target() + ' = ' + expr(2, loops, pure) + ' ' + pick(['<<', '>>>', '>>', '&']) + ' '
            + expr(0, loops, pure) + ';\n';
        case 15: return indent + target() + ' = -' + target() + ';\n';
        case 16: return indent + target() + ' = ' + expr(0, loops, pure) + ' ' + pick(['+', '-', '*']) + ' '
            + expr(0, loops, pure) + ';\n';
        case 17: return indent + target() + ' = ' + pick(['o.p', 'o.q', 'xs[' + index(loops) + ']', 'cnt.n']) + ';\n';
        case 18: return indent + 'if (' + cond(loops, pure) + ') return ' + pick(['x', '[x, y, ' + expr(1, loops, pure) + ']'])
            + ';\n';
        case 19: case 20:
            return indent + 'if (' + cond(loops, pure) + ') throw ' + pick(['new RangeError("r")', 'x', '"s"', 'w'])
                + ';\n';
        case 21: return indent + target() + ' = ' + pick(['h', 'Math.imul.bind(null, 3)', 'Math.trunc']) + '('
            + expr(1, loops, pure) + ');\n';
        case 22: case 23: return indent + pick(['o.p', 'o.q', 'xs.length', 'cnt.s']) + ' = ' + expr(1, loops, pure) + ';\n';
        default: return indent + target() + ' = ' + expr(1, loops, pure) + ';\n';
        }
        return indent + 'x = (x + ' + expr(0, loops, pure) + ') | 0;\n';
    }
    const inits = scalars.slice(0, 4).map(v => v + ' = ' + (int(3) ? loopScalar() : expr(1, [], false))).join(', ');
    let body = '';
    const loopsTop = 1 + int(2);
    for (let k = 0; k < loopsTop; k++) body += loop(0, [], [], '        ');
    if (int(3) === 0) body += block(1 + int(2), 1, [], [], '        ', false);
    // A try block keeps the tier out of the loops inside it.
    if (int(10) === 0) {
        body = '        try {\n' + body + '        } catch (e) {\n            if (limit(e)) throw e;\n'
            + '            w = e instanceof Error ? e.name : e;\n        }\n';
    }
    const fn = '    return function f(a, b, xs, o) {\n        ' + declare + ' ' + inits + ', k = 0, m = 0;\n' + body
        + '        return [x, y, z, w, a, b, k, m];\n    };\n';
    const calls = [];
    for (let k = 1 + int(5); k > 0; k--) {
        // Surplus arguments keep the tier out, and missing ones read as undefined.
        const arity = int(10) ? 4 : pick([2, 3, 5]);
        const number = () => pick(int(3) ? loopInts : loopFloats);
        calls.push('[' + (int(4) === 0) + ', ' + arity + ', ' + (int(4) ? number() : loopScalar()) + ', '
            + (int(4) ? number() : loopScalar()) + ', ' + loopArray() + ', ' + loopObject() + ']');
    }
    return (strict ? '"use strict";\n' : '') + programScalar + loopHelpers
        + 'let late;\n'
        + 'const f = (function make(c0, c1) {\n' + fn + '})(' + loopScalar() + ', ' + loopScalar() + ');\n'
        + 'late = ' + loopScalar() + ';\n'
        + 'globalThis.$g0 = ' + loopScalar() + '; globalThis.$g1 = ' + pick(loopFloats) + ';\n'
        + 'const out = [];\n'
        + 'for (const make of [\n    ' + calls.map(c => '() => ' + c).join(',\n    ') + '\n]) {\n'
        + '    let args, line;\n'
        + '    try {\n'
        + '        args = make();\n'
        + '        const r = f.apply(args[0] ? args[5] : undefined, args.slice(2, 2 + args[1]).concat([7]).slice(0, args[1]));\n'
        + '        line = Array.isArray(r) ? r.map(scalar).join(",") : scalar(r);\n'
        + '    } catch (e) {\n'
        + '        if (limit(e)) {\n'
        + '            out.push("limit");\n'
        + '            break;\n'
        + '        }\n'
        + '        line = "throws " + (e instanceof Error ? e.name : scalar(e));\n'
        + '    }\n'
        // Printing an array of long strings can reach Sandbolt's heap limit.
        + '    try {\n'
        + '        out.push(line, dump(args && args[4]) + " " + cnt.n + " " + cnt.s);\n'
        + '    } catch (e) {\n'
        + '        if (!limit(e)) throw e;\n'
        + '        out.push("limit");\n'
        + '        break;\n'
        + '    }\n'
        + '}\n'
        + 'delete globalThis.$g0; delete globalThis.$g1;\n'
        + 'return out.join("\\n");\n';
}

runPrograms('loop', loopProgram);