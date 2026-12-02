// Random sequences of property adds, deletes and redefinitions that cross
// the six inline slots of an object and come back, run on several kinds of
// object in turn, so the same sites see several layouts. Snapshots compare
// key order through Object.keys, for-in, JSON.stringify and Reflect.ownKeys,
// with each own property's value and attributes. Hot reader and writer
// functions read and write through their caches as layouts change.

const layoutNames = ['a', 'b', 'c', 'd', 'e', 'f', 'g', 'h', 'i', 'j', 'k', 'l'];
const layoutOdd = ['"0"', '"1"', '"2"', '"10"', '"4294967294"', '"4294967295"', '"-1"', '"01"', '"1.5"', '"-0"',
    '7', '0', '2', 's0', 's1', '"length"', '"constructor"', '"toString"', '"__proto__"', '"9007199254740993"'];
const layoutValues = ['1', '2', '(-0)', 'NaN', '2147483648', '0.5', '"v"', '""', 'true', 'null', 'undefined',
    '{ x: 1 }', '[1, 2]', '-7'];
const layoutKinds = ['{}', '{ a: 1, b: 2, c: 3 }', '{ h: 1, g: 2, f: 3, e: 4, d: 5, c: 6, b: 7 }', 'Object.create(proto)',
    'Object.create(null)', '[]', '[1, 2, 3]', 'new Fields()', '(() => 0)', 'new String("ab")', '/x/g',
    'new Uint8Array(3)', 'new Proxy({}, traps)', '{ 2: "two", b: 1, 1: "one", [s0]: 0 }', 'Object.create(setters)'];
const layoutHelpers = `const log = [];
const note = s => { if (log.length < 64) log.push(s); };
const s0 = Symbol('s0'), s1 = Symbol('s1');
const proto = { inherited: 1, b: 'proto b', [s0]: 'proto symbol' };
Object.defineProperty(proto, 'hidden', { value: 2, enumerable: false });
const setters = Object.create(proto, {
    c: { set(v) { note('setter c ' + scalar(v)); }, get() { return 'getter c'; }, enumerable: true },
    d: { value: 'fixed', writable: false, enumerable: true },
});
class Fields { z = 1; y = 2; #p = 3; }
const traps = {
    defineProperty(t, k, d) { note('define ' + String(k)); return Reflect.defineProperty(t, k, d); },
    deleteProperty(t, k) { note('delete ' + String(k)); return Reflect.deleteProperty(t, k); },
    ownKeys(t) { note('ownKeys'); return Reflect.ownKeys(t); },
};
const protos = [Object.prototype, proto, setters, null, Array.prototype, Function.prototype, String.prototype,
    RegExp.prototype, Uint8Array.prototype, Fields.prototype];
const name = p => protos.indexOf(p) >= 0 ? 'P' + protos.indexOf(p) : 'other';
function snap(o) {
    if (o === null || (typeof o !== 'object' && typeof o !== 'function')) return scalar(o);
    const forIn = [];
    for (const k in o) forIn.push(k);
    let json;
    // An index key can make an array's length huge, and JSON visits every index.
    try { json = Array.isArray(o) && o.length > 64 ? 'long' : JSON.stringify(o); } catch (e) { json = e.name; }
    const own = Reflect.ownKeys(o).map(k => {
        const d = Object.getOwnPropertyDescriptor(o, k);
        return String(k) + ('value' in d ? '=' + scalar(d.value) : ':' + typeof d.get + typeof d.set)
            + (d.writable === false ? '!w' : '') + (d.enumerable ? '' : '!e') + (d.configurable ? '' : '!c');
    });
    return name(Object.getPrototypeOf(o)) + ' keys ' + Object.keys(o).join(',') + ' in ' + forIn.join(',')
        + ' json ' + json + ' own ' + own.join(',') + (Object.isExtensible(o) ? '' : ' !x');
}
`;

function layoutProgram() {
    const strict = int(2) === 0;
    const name = () => pick(layoutNames.slice(0, 4 + int(9)));
    const key = () => int(4) ? JSON.stringify(name()) : pick(layoutOdd);
    const value = () => pick(layoutValues);
    const flag = () => pick(['true', 'false']);
    // Hot writers and readers, each one site for every object it sees.
    const sites = [];
    for (let n = 1 + int(4); n > 0; n--) sites.push(name());
    let fns = '';
    sites.forEach((k, n) => {
        fns += 'function w' + n + '(o, v) { o.' + k + ' = v; }\nfunction r' + n + '(o) { return o.' + k + '; }\n';
    });
    function op() {
        switch (int(26)) {
        case 0: case 1: case 2: case 3: case 4: return 'o.' + name() + ' = ' + value() + ';';
        case 5: case 6: return 'o[' + key() + '] = ' + value() + ';';
        case 7: case 8: case 9: return 'delete o.' + name() + ';';
        case 10: return 'delete o[' + key() + '];';
        case 11: return 'Object.defineProperty(o, ' + (fixed ? JSON.stringify(name()) : key()) + ', { value: ' + value() + ', writable: ' + flag()
            + ', enumerable: ' + flag() + ', configurable: ' + flag() + ' });';
        case 12: {
            const k = name();
            return 'Object.defineProperty(o, "' + k + '", { get() { note("get ' + k + '"); return ' + value()
                + '; }, set(v) { note("set ' + k + ' " + scalar(v)); }, enumerable: ' + flag() + ', configurable: true });';
        }
        case 13: return 'Object.assign(o, { ' + name() + ': ' + value() + ', ' + name() + ': ' + value() + ' });';
        case 14: return 'o = { ...o, ' + name() + ': ' + value() + ' };';
        case 15: {
            // V8 mishandles a second integrity change, and index properties
            // redefined after one, so a program makes one and then leaves
            // index keys alone in defineProperty.
            if (fixed) return 'o.' + name() + ' = 1;';
            fixed = true;
            return pick(['Object.freeze(o);', 'Object.seal(o);', 'Object.preventExtensions(o);']);
        }
        case 16: return pick(['Object.setPrototypeOf(o, ' + pick(['proto', 'setters', 'null', 'Object.prototype']) + ');',
            'o.__proto__ = ' + pick(['proto', 'setters', 'null', '5']) + ';']);
        case 17: case 18: case 19: return 'w' + int(sites.length) + '(o, ' + value() + ');';
        case 20: case 21: return 'note(scalar(r' + int(sites.length) + '(o)));';
        case 22: {
            // Many adds at once, then deletes back below the inline slots.
            const ks = layoutNames.slice(0, 6 + int(6));
            return ks.map(k => 'o.' + k + ' = ' + value() + ';').join(' ') + ' '
                + ks.filter(() => int(2)).map(k => 'delete o.' + k + ';').join(' ');
        }
        case 23: return 'note(String(' + key() + ' in o) + Object.prototype.hasOwnProperty.call(o, ' + key() + '));';
        case 24: return 'note(Object.entries(o).length + ":" + Object.values(o).map(scalar).join("/"));';
        default: return 'note(scalar(o.' + name() + '));';
        }
    }
    const ops = [];
    let fixed = false;
    for (let n = 6 + int(26); n > 0; n--) ops.push(int(4) === 0 ? 'snaps.push(snap(o));' : op());
    ops.push('snaps.push(snap(o));');
    const kinds = [];
    for (let n = 1 + int(4); n > 0; n--) kinds.push(pick(layoutKinds));
    const rounds = 2 + int(10);
    return (strict ? '"use strict";\n' : '') + programScalar + layoutHelpers + fns
        + 'const out = [];\nlet last;\n'
        + 'for (let r = 0; r < ' + rounds + '; r++) {\n'
        + '    const snaps = [];\n'
        + '    let o = [' + kinds.map(k => '() => (' + k + ')').join(', ') + '][r % ' + kinds.length + ']();\n'
        + '    try {\n'
        + ops.map(s => '        ' + s + '\n').join('')
        + '    } catch (e) {\n'
        + '        snaps.push("throws " + (e instanceof Error ? e.name : scalar(e)));\n'
        + '    }\n'
        + '    const text = snaps.join("\\n") + "\\n" + log.splice(0).join(",");\n'
        + '    if (text !== last) out.push(r + " " + text);\n'
        + '    last = text;\n'
        + '}\n'
        + 'return out.join("\\n");\n';
}

runPrograms('layout', layoutProgram);
