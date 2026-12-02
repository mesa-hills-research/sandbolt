// Random constructors, classes and `new` sites run many times. Constructors
// whose bodies only store fields, and `Class.create` wrappers, are the forms
// construction templates build without entering them. Between rounds the
// program changes what a template depends on: prototypes and their setters,
// frozen and proxy prototypes, the global path of a nested `new`, the class
// a derived class extends, and what a base constructor returns. A round's
// object is printed when its description changes.

const ctorKeys = ['x', 'y', 'z', 'w', 'v', 'u', 't', 's'];
const ctorArgs = ['1', '2', '0', '(-0)', '""', '"s"', 'NaN', 'null', 'undefined', '0n', '7n', '{}', '[]', '2.5',
    '(-1)', 'true', 'false', '2147483647', '"0"'];
const ctorHelpers = `const log = [];
const note = s => { if (log.length < 64) log.push(s); };
const protos = [Object.prototype, Function.prototype, Array.prototype];
const name = p => p === null ? 'null' : protos.indexOf(p) >= 0 ? 'P' + protos.indexOf(p) : 'other';
const peeks = [];
let mode = 0, counter = 0, junk = [];
function describe(o) {
    if (o === null || (typeof o !== 'object' && typeof o !== 'function')) return scalar(o);
    const parts = Reflect.ownKeys(o).map(k => {
        const d = Object.getOwnPropertyDescriptor(o, k);
        return String(k) + ('value' in d ? '=' + scalar(d.value) : ':' + typeof d.get + typeof d.set)
            + (d.writable === false ? '!w' : '') + (d.enumerable ? '' : '!e') + (d.configurable ? '' : '!c');
    });
    return name(Object.getPrototypeOf(o)) + '{' + parts.join(',') + '}' + (Object.isExtensible(o) ? '' : '!x')
        + peeks.map(p => p(o)).join('');
}
const traps = {
    get(t, k, r) { note('get ' + String(k)); return Reflect.get(t, k, r); },
    set(t, k, v, r) { note('set ' + String(k)); return Reflect.set(t, k, v, r); },
    has(t, k) { note('has ' + String(k)); return Reflect.has(t, k); },
    defineProperty(t, k, d) { note('define ' + String(k)); return Reflect.defineProperty(t, k, d); },
    getOwnPropertyDescriptor(t, k) { note('own ' + String(k)); return Reflect.getOwnPropertyDescriptor(t, k); },
};
const Class = { create() { return function () { this.initialize.apply(this, arguments); }; } };
`;

function ctorProgram(i) {
    const strict = int(2) === 0;
    // Deleting a property of Object.prototype ends templates in the engine for
    // good, so only a batch's last program changes it. The others put their
    // own object `root` between their prototypes and Object.prototype.
    const objectRoot = i === count - 1;
    const ctors = [];
    let defs = '';
    const n = 1 + int(3);
    const keysOf = [];
    let privates = false;
    // A field-storing body: optional `if (!a) a = n;` lines, then distinct
    // `this.key = rhs` stores.
    function fieldBody(name, params, nested, exact) {
        let s = '';
        const defaults = new Set();
        for (const p of params) {
            if (int(3) === 0) {
                s += '    if (!' + p + ') ' + p + ' = ' + pick(['0', '3', '5', '(-1)', '7']) + ';\n';
                defaults.add(p);
            }
        }
        const keys = [];
        const count = 1 + int(params.length + 4);
        for (let k = 0; k < count && keys.length < (exact ? 8 : 9); k++) {
            const key = pick(ctorKeys);
            if (keys.includes(key) && (exact || int(6))) continue;
            keys.push(key);
            const p = params.length ? pick(params) : null;
            const rhs = nested && k === 0 ? 'new NS.A.' + nested + '(' + params.slice(0, int(params.length + 1)).join(', ') + ')'
                : p === null || int(4) === 0 ? String(int(100) - 3)
                : exact && defaults.has(p) ? p
                : pick([p, p, p + ' ? ' + p + ' : ' + pick(['1', '9', '(-4)']), '(' + p + ')']);
            s += '    this.' + key + ' = ' + rhs + ';\n';
        }
        // Statements that keep the body from being a field store list.
        switch (exact ? -1 : int(20)) {
        case 0: s += '    note("' + name + '");\n'; break;
        case 1: s += '    this.' + pick(ctorKeys) + ' = this.' + keys[0] + ';\n'; break;
        case 2: s += '    return ' + pick(['this', '{}', '1', 'undefined', 'mode ? {} : this']) + ';\n'; break;
        case 3: s += '    this.nt = new.target === ' + name + ';\n'; break;
        case 4: s += '    this.n = arguments.length;\n'; break;
        default: break;
        }
        keysOf.push(keys);
        return s;
    }
    const names = [];
    for (let c = 0; c < n; c++) names.push('C' + c);
    const nestC0 = n >= 2 && int(2) === 0;
    const params = () => ['a', 'b', 'c', 'd'].slice(0, int(5));
    // Later constructors are defined first, so a class can extend them.
    for (let c = n - 1; c >= 0; c--) {
        const name = names[c];
        // Half the programs with two or more constructors have C0 build C1
        // in a nested `new`, with C1 a plain field store so both have templates.
        const nested = c === 0 && nestC0 ? 'C1' : c > 1 && c + 1 < n && int(3) === 0 ? names[c + 1] : null;
        const ps = params();
        // C0, which most sites build, and a constructor it builds in a
        // nested `new`, have bodies a template takes.
        const exact = c === 0 || (c === 1 && (nestC0 || int(2) === 0));
        switch (c === 1 && nestC0 ? 0 : exact ? int(13) : int(20)) {
        case 0: case 1: case 2: case 3: case 4: case 5: case 6: case 7: case 8:
            defs += 'function ' + name + '(' + ps.join(', ') + ') {\n' + fieldBody(name, ps, nested, exact) + '}\n';
            if (int(2)) defs += name + '.prototype.' + pick(ctorKeys) + ' = ' + pick(ctorArgs) + ';\n';
            break;
        case 9: case 10: case 11: case 12:
            defs += 'const ' + name + ' = Class.create();\n' + name + '.prototype = {\n    initialize: function ('
                + ps.join(', ') + ') {\n' + fieldBody(name, ps, nested, exact).replace(/^/gm, '    ') + '    },\n};\n';
            break;
        case 13: case 14: case 15: case 16: case 17: {
            // A class with fields, private state, accessors and maybe a base.
            const base = c + 1 < n && int(2) ? names[c + 1] : int(3) === 0 ? 'Base' : null;
            const keys = [];
            let body = '';
            for (let k = int(4); k > 0; k--) {
                const key = pick(ctorKeys);
                keys.push(key);
                body += '    ' + key + ' = ' + pick(['1', '"f"', 'this.' + pick(ctorKeys), '++counter', 'mode',
                    'this.constructor === ' + name, '(note("init ' + key + '"), 2)']) + ';\n';
            }
            if (int(2)) {
                body += '    #p = ++counter;\n    static peek(o) { return #p in o ? "#" + o.#p : ""; }\n';
                privates = true;
            }
            if (int(3) === 0) body += '    static { note("static ' + name + '"); }\n';
            if (int(2)) body += '    get ' + pick(ctorKeys) + '() { note("get"); return 4; }\n';
            if (int(2)) body += '    set ' + pick(ctorKeys) + '(v) { note("set " + scalar(v)); }\n';
            const args = ps.join(', ');
            body += '    constructor(' + args + ') {\n';
            if (base) body += '        ' + pick(['super(' + args + ');', 'super(...arguments);', 'super();']) + '\n';
            for (const p of ps) {
                if (int(2)) {
                    const key = pick(ctorKeys);
                    keys.push(key);
                    body += '        this.' + key + ' = ' + p + ';\n';
                }
            }
            if (int(5) === 0) body += '        this.nt = new.target === ' + name + ';\n';
            if (int(6) === 0) body += '        if (mode === 2) return { r: 1 };\n';
            body += '    }\n';
            defs += 'class ' + name + (base ? ' extends ' + base : '') + ' {\n' + body + '}\n';
            if (body.includes('static peek')) defs += 'peeks.push(' + name + '.peek);\n';
            keysOf.push(keys);
            break;
        }
        default:
            defs += 'const ' + name + ' = function ' + name + '(' + ps.join(', ') + ') {\n' + fieldBody(name, ps, nested, exact)
                + '};\n';
            break;
        }
        ctors.push(name);
    }
    const base = 'class Base {\n    q = 1;\n    constructor(a) {\n        if (mode === 1) return Object.freeze({ f: a });\n'
        + '        if (mode === 3) return new Proxy({}, traps);\n        this.ba = a;\n    }\n}\n';
    const setup = 'globalThis.NS = { A: { ' + ctors.map(c => c + ': ' + c).join(', ') + ' } };\n'
        + ctors.map(c => 'protos.push(' + c + '.prototype);\n').join('')
        + (objectRoot ? '' : ctors.map(c => 'if (Object.getPrototypeOf(' + c + '.prototype) === Object.prototype) '
            + 'Object.setPrototypeOf(' + c + '.prototype, root);\n').join(''));
    const target = () => int(5) < 3 ? 'C0' : pick(ctors);
    const key = c => pick(keysOf[ctors.indexOf(c)]?.length ? keysOf[ctors.indexOf(c)] : ctorKeys);
    function mutation() {
        const c = target();
        const k = key(c);
        // The first kinds leave a template valid or make it fill again, and
        // the last ones end the templates of a constructor.
        switch (int(int(3) ? 12 : 17)) {
        case 0: return c + '.prototype = ' + pick(['{}', 'Object.create(' + target() + '.prototype)', 'null', '5',
            '{ initialize: function (a) { this.i = a; } }']) + '; protos.push(' + c + '.prototype);';
        case 1: return 'Object.defineProperty(' + c + '.prototype, "' + k + '", { set(v) { note("setter " + scalar(v)); }, configurable: true });';
        case 2: return 'Object.defineProperty(' + c + '.prototype, "' + k + '", { value: 1, writable: false, configurable: true });';
        case 3: return 'delete ' + c + '.prototype.' + k + ';';
        case 4: return objectRoot ? 'Object.defineProperty(Object.prototype, "' + k + '", { set(v) { note("object setter"); }, configurable: true }); cleanup.push("' + k + '");'
            : 'Object.defineProperty(root, "' + k + '", { set(v) { note("root setter"); }, configurable: true });';
        case 5: return pick(['NS.A.' + c + ' = ' + target() + ';', 'NS.A = { ' + c + ': ' + target() + ' };', 'delete NS.A;',
            'NS.A.' + c + ' = function () { this.other = 1; };', 'NS = { A: { ' + c + ': ' + c + ' } };']);
        case 6: return 'Object.setPrototypeOf(' + c + '.prototype, gp); Object.defineProperty(gp, "' + k
            + '", { get() { return 3; }, configurable: true });';
        case 7: return 'for (let g = 0; g < 3000; g++) junk.push([g, { g }]); junk = [];';
        case 8: {
            // Base returns a frozen object in mode 1. Node adds private
            // fields to it, and Sandbolt and QuickJS-ng follow the stage 3
            // proposal that makes that throw, so programs with private
            // fields leave mode 1 out.
            const mode = int(4);
            return 'mode = ' + (privates && mode === 1 ? 2 : mode) + ';';
        }
        case 9: return c + '.prototype.' + k + ' = ' + pick(ctorArgs) + ';';
        case 10: return 'Object.defineProperty(' + c + '.prototype, "' + k + '", { get() { note("getter"); return 2; }, configurable: true });';
        case 11: return 'Object.setPrototypeOf(gp, ' + pick(['null', 'Object.prototype', target() + '.prototype']) + ');';
        case 12: return 'Object.freeze(' + c + '.prototype);';
        case 13: return 'Object.setPrototypeOf(' + c + '.prototype, new Proxy({}, traps));';
        case 14: return 'Object.setPrototypeOf(' + c + ', ' + pick(['Base', target(), 'Function.prototype']) + ');';
        case 15: return 'Object.preventExtensions(' + c + '.prototype);';
        default: return pick(['Object.defineProperty(' + c + ', "prototype", { value: ' + target() + '.prototype });',
            'gp.' + k + ' = 1; Object.freeze(gp);']);
        }
    }
    function construct() {
        const c = target();
        const args = Array.from({length: int(5)}, () => pick(ctorArgs)).join(', ');
        switch (int(20)) {
        case 0: return 'Reflect.construct(' + c + ', [' + args + '], ' + pick([target(), 'Base', 'Object', 'Bound',
            'new Proxy(' + target() + ', traps)']) + ')';
        case 1: return 'new (new Proxy(' + c + ', {}))(' + args + ')';
        case 2: return 'new (new Proxy(' + c + ', { construct(t, a, nt) { note("construct"); return Reflect.construct(t, a, nt); } }))(' + args + ')';
        case 3: case 4: case 5: return 'make' + ctors.indexOf(c) + '(' + args + ')';
        case 6: case 7: return 'new NS.A.' + c + '(' + args + ')';
        default: return 'new ' + c + '(' + args + ')';
        }
    }
    const rounds = 8 + int(48);
    const sites = 1 + int(3);
    // Templates fill and hit in the first rounds, before anything changes.
    const warm = 3 + int(12);
    let loop = '';
    for (let r = warm; r < rounds; r++) {
        if (int(8) === 0) {
            loop += '        if (r === ' + r + ') {\n            try {\n                ' + mutation() + '\n'
                + '            } catch (e) {\n                out.push(r + " mutation throws " + e.name);\n            }\n        }\n';
        }
    }
    const exprs = [];
    for (let s = 0; s < sites; s++) exprs.push(construct());
    const pickSite = exprs.slice(0, -1).map((e, k) => 'r % ' + sites + ' === ' + k + ' ? ' + e + ' : ').join('')
        + exprs[exprs.length - 1];
    // Some programs allocate between constructions, so collections run while
    // templates are live and a template build can need one first.
    if (int(8) === 0) loop += '        junk = new Array(' + pick(['1 << 14', '1 << 16', '1 << 17']) + ').fill(r);\n';
    loop += '        let o;\n        try {\n            o = ' + pickSite + ';\n'
        + '            const d = describe(o);\n'
        + '            if (d !== last) { out.push(r + " " + d); last = d; }\n'
        + '        } catch (e) {\n'
        + '            const d = "throws " + (e instanceof Error ? e.name : scalar(e));\n'
        + '            if (d !== last) { out.push(r + " " + d); last = d; }\n'
        + '        }\n';
    // A site that builds one constructor's objects across rounds, called once per round.
    let makers = '';
    ctors.forEach((c, k) => {
        makers += 'function make' + k + '(a, b, c, d) { return new ' + c + '(a, b, c, d); }\n';
    });
    // A burst of constructions at one site allocates enough for collections to
    // fall due while templates build, and may change the prototype half way.
    let burst = '';
    if (int(48) === 0) {
        burst = '    let made;\n    for (let b = 0; b < 40000; b++) {\n'
            + (int(2) ? '        if (b === 20000) {\n            try { ' + mutation() + ' } catch (e) { out.push("burst mutation throws " + e.name); }\n        }\n' : '')
            + '        made = new C0(b, b & 1 ? "x" : 0, b % 3);\n    }\n    out.push("burst " + describe(made));\n';
    }
    return (strict ? '"use strict";\n' : '') + programScalar + ctorHelpers
        + 'const gp = {};\nconst root = {};\nconst cleanup = [];\nconst Bound = function () {}.bind(null);\n' + base + defs + setup + makers
        + 'const out = [];\nlet last;\n'
        + 'try {\n'
        + '    for (let r = 0; r < ' + rounds + '; r++) {\n' + loop + '    }\n'
        + burst
        + '} finally {\n'
        + '    for (const k of cleanup) delete Object.prototype[k];\n'
        // Deleting a global property turns the global object into a dictionary,
        // after which nested templates never fill, so the name stays.
        + '    globalThis.NS = undefined;\n'
        + '}\n'
        + 'return out.join("\\n") + "\\n" + log.join(",");\n';
}

runPrograms('construct', ctorProgram);
