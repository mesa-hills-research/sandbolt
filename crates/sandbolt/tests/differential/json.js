function tree(depth, i) {
    switch (int(depth ? 7 : 5)) {
    case 0: return null;
    case 1: return int(2) === 0;
    case 2: return randomText(int(14));
    case 3: return randomFloat(i);
    case 4: return undefined;
    case 5: {
        const a = new Array(int(7));
        for (let j = 0; j < a.length; j++) if (int(4)) a[j] = tree(depth - 1, i + j);
        return a;
    }
    default: {
        const o = {};
        for (let j = 0, size = int(8); j < size; j++) {
            const k = int(3) ? pick(['__proto__', 'constructor', '01', '0', '10', '2', 'a', 'x', 'toJSON', ''])
                : randomText(int(7));
            Object.defineProperty(o, k, {value: tree(depth - 1, i + j), enumerable: true, configurable: true});
        }
        return o;
    }
    }
}
function jsonSource(depth) {
    switch (int(depth ? 7 : 5)) {
    case 0: return 'null';
    case 1: return int(2) === 0 ? 'true' : 'false';
    case 2: return quote(randomText(int(16)));
    case 3: return int(900719925) + '.' + int(1000000000) + 'e' + (int(699) - 350);
    case 4: return pick(['-0', '1e400', '-1e-999', '2.4703282292062328e-324', '9007199254740993', '1.005']);
    case 5: {
        const a = [];
        for (let j = 0, n = int(8); j < n; j++) a.push(jsonSource(depth - 1));
        return '[' + a.join(pick([',', ',\t', ',\r\n'])) + ']';
    }
    default: {
        const props = [];
        for (let j = 0, n = int(8); j < n; j++) {
            props.push(quote(pick(['0', '01', '__proto__', 'x', 'a', '', randomText(int(7))])) + ': ' + jsonSource(depth - 1));
        }
        return '{ ' + props.join(', ') + ' }';
    }
    }
}
const indent = [undefined, 0, 1, 2, 10, 11, -2, 0.5, Infinity, ' abcdefghijklmnopqrstuvwxyz', '😀😀😀😀😀😀', '\ud800', new Number(3), new String(' '), true];
function stringified(v, space) {
    const unboxed = typeof space === 'object' ? space.valueOf() : space;
    const op = typeof unboxed === 'number' && unboxed > 0 && unboxed < 1 ? 'json.fractional-space' : 'json.stringify';
    check(op, [v, unboxed], () => JSON.stringify(v, null, space));
    check('json.replacer-list', v, () => JSON.stringify(v, ['a', 'x', 1, '0', '01', '10', 'x', new String('2'), '__proto__', true]));
    check('json.replacer', v, () => {
        const log = [];
        const result = JSON.stringify(v, function (k, x) {
            log.push([k, typeof x, Object.prototype.hasOwnProperty.call(this, k)]);
            return k === 'x' || k === '1' || x === null ? undefined : typeof x === 'string' ? '<' + x + '>' : x;
        });
        return [result, log];
    });
}
function parsed(s) {
    check('json.parse', s, () => JSON.parse(s));
    check('json.reviver', s, () => {
        const calls = [];
        const result = JSON.parse(s, function (key, value, context) {
            calls.push([key, typeof value, context === undefined ? null : context.source]);
            return key === 'x' || key === '1' ? undefined : typeof value === 'number' ? -value : value;
        });
        return [result, calls];
    });
}
for (let i = 0; i < count; i++) {
    let value = tree(4, i);
    let s = jsonSource(4);
    if (i % 19 === 0) {
        for (let j = 0, depth = 8 + int(57); j < depth; j++) {
            if (int(2)) {
                value = [value, , null];
                s = '[' + s + ',null,1]';
            } else {
                value = {a: value, b: null};
                s = '{"a":' + s + ',"b":null}';
            }
        }
    }
    stringified(value, pick(indent));
    parsed(i % 5 === 0 ? '\n\r\t ' + s + ' ' : s);
    if (i % 3 === 0) parsed(s.slice(0, int(s.length)) + pick([']', 'true', '\0', '\u00a0', ',']));
}
for (const s of ['"\\uD800"', '"\\uDFFF"', '"\\uD800\\uDC00"', '"\\uD800a"', '"a\\uDC00"', '"\ud800"',
    '"\\/\\\\\\\"\\b\\f\\r\\n\\t"', '"\\u2028\\u2029"', '"\u2028\u2029"', '"\\v"', '"\\x01"', '"\0"', '"\\0"',
    '"\\u0"', '"\\ugggg"', '"\\u000"', '"\\u0000"', '[]', '{}', '1e-2', '+2', '.1', '1.', '1e', '00', 'NaN',
    'Infinity', 'true ', 'false\ufeff', '\u00a0null', '\ufeffnull', '{"__proto__":1,"__proto__":3}',
    '{"2":0,"1":1,"01":2,"x":{},"a":[1,2,3],"a":3}', '[,,]', '[0,]', '{"x":0,}', '{x:0}', 'null null']) parsed(s);
for (const v of [undefined, NaN, Infinity, -0, Number.MIN_VALUE, Number.MAX_VALUE, '\ud800', '\udfff', '😀',
    [undefined, , null, function () {}, Symbol()], {a: undefined, x: Symbol(), b() {}}, {a: [0, , undefined], x: 'value'}]) {
    for (const space of indent) stringified(v, space);
}
for (const source of [
    'const x = {}; x.self = x; JSON.stringify(x)',
    'JSON.stringify(3n)',
    'JSON.stringify({x:3n, toJSON(key) {return [key, Number(this.x)];}})',
    'JSON.stringify({x:{toJSON(key) { return key; }}, toJSON: false})',
    'JSON.stringify(new Date(0))',
    'JSON.stringify(new Date(NaN))',
    'JSON.stringify([new Number(NaN), new String("x"), new Boolean(false)])',
    'JSON.stringify([1n, Symbol(), undefined], (k, v) => typeof v === "bigint" ? String(v) : v)',
    'JSON.stringify({get a() {delete this.b; return undefined;}, b: 1})',
    'JSON.parse("[1,2,3]", function(k, v, ctx) {if (k === "0") this[1] = "changed"; return [v, ctx.source];})',
    'JSON.parse("{\\"a\\":1,\\"b\\":2}", function(k, v, ctx) {if (k === "a") this.b = -0; return [v, ctx.source];})'
]) check('json.protocol', source, () => eval(source));
