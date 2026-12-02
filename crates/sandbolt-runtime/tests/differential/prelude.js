// Xorshift32, with zero mapped to a nonzero state.
let state = seed || 0xfabb11e1;
function next() {
    state ^= state << 13;
    state ^= state >>> 17;
    state ^= state << 5;
    return state >>> 0;
}
const int = n => next() % n;
const pick = xs => xs[int(xs.length)];
const digits = '0123456789abcdef';
function hex(n, width) {
    let s = '';
    for (let i = 0; i < width; i++, n >>>= 4) s = digits[n & 15] + s;
    return s;
}
const bits = new DataView(new ArrayBuffer(8));
function number(hi, lo) {
    bits.setUint32(0, hi);
    bits.setUint32(4, lo);
    return bits.getFloat64(0);
}
const randomNumber = () => number(next(), next());
const numberEdges = [0, -0, 1, -1, 0.5, -0.5, 0.1, -0.1, NaN, Infinity, -Infinity,
    Number.MAX_VALUE, -Number.MAX_VALUE, Number.MIN_VALUE, -Number.MIN_VALUE,
    number(0x000fffff, 0xffffffff), number(0x00100000, 0), 2 ** -24, 2 ** -25,
    65504, 65520, 9007199254740991, 9007199254740992, -9007199254740992];
const randomFloat = i => i % 4 === 0 ? pick(numberEdges) : randomNumber();

function quote(s) {
    let text = '"';
    for (let i = 0; i < s.length; i++) {
        const c = s.charCodeAt(i);
        text += c === 34 || c === 92 ? '\\' + s[i]
            : c < 32 || c > 126 ? '\\u' + hex(c, 4) : s[i];
    }
    return text + '"';
}

function encode(value) {
    if (typeof value === 'string') return quote(value);
    if (typeof value === 'number') {
        if (value !== value) return 'n:nan';
        bits.setFloat64(0, value);
        return 'n:' + hex(bits.getUint32(0), 8) + hex(bits.getUint32(4), 8);
    }
    if (typeof value === 'bigint') return String(value) + 'n';
    if (Array.isArray(value)) {
        const items = [];
        for (let i = 0; i < value.length; i++) {
            items.push(Object.prototype.hasOwnProperty.call(value, i) ? encode(value[i]) : '<hole>');
        }
        return '[' + items.join(',') + ']';
    }
    if (value !== null && typeof value === 'object') {
        return '{' + Object.keys(value).map(k => quote(k) + ':' + encode(value[k])).join(',') + '}';
    }
    return String(value);
}

if (typeof print === 'undefined') globalThis.print = line => console.log(line);
function check(op, input, run) {
    const arg = encode(input);
    let result;
    try {
        result = run();
    } catch (error) {
        print(op + '\t' + arg + '\tthrows ' + error.name);
        return;
    }
    print(op + '\t' + arg + '\t' + encode(result));
}

const textEdges = ['\0', '\b', '\t', '\n', '\f', '\r', ' ', '"', '\\', '\u0085', '\u00a0',
    '\u0345', '\u1680', '\u180e', '\u2000', '\u200d', '\u2028', '\u2029', '\u202f', '\u205f',
    '\u3000', '\ufeff', '\ud800', '\udfff', '😀', 'a', 'ß', 'İ', 'Σ', '\u0300', '\u0315', '\u0327'];
function randomText(length) {
    let s = '';
    for (let i = 0; i < length; i++) {
        s += int(3) ? pick(textEdges) : String.fromCodePoint(int(0x110000));
    }
    return s;
}

// Generated programs. Each draw is a self-contained program, so it can run
// without the prelude, and its input names the draw with a hash of its text.
const programScalar = `const bits = new DataView(new ArrayBuffer(8));
function scalar(v) {
    if (typeof v === 'number') {
        if (v !== v) return 'NaN';
        bits.setFloat64(0, v);
        return bits.getUint32(0).toString(16) + ':' + bits.getUint32(4).toString(16);
    }
    // Loops can build long strings, so a long one prints its ends and length.
    if (typeof v === 'string') {
        return v.length > 40 ? JSON.stringify(v.slice(0, 16) + '..' + v.slice(-16)) + v.length : JSON.stringify(v);
    }
    // A large BigInt prints its low 64 bits and its length in hex, both linear.
    if (typeof v === 'bigint') {
        return v >= -(2n ** 64n) && v <= 2n ** 64n ? v + 'n' : BigInt.asUintN(64, v) + 'n/' + v.toString(16).length;
    }
    if (typeof v === 'object' && v !== null) return 'object';
    return typeof v === 'function' || typeof v === 'symbol' ? typeof v : String(v);
}
`;

function programHash(text) {
    let h = 0x811c9dc5;
    for (let k = 0; k < text.length; k++) h = Math.imul(h ^ text.charCodeAt(k), 0x01000193);
    return hex(h >>> 0, 8);
}

function runPrograms(op, generate) {
    for (let i = 0; i < count; i++) {
        const text = generate(i);
        const name = 'p' + i + ':' + programHash(text);
        if (show >= 0) {
            if (i === show) print('source\t' + quote(name) + '\t' + quote(text));
            continue;
        }
        check(op, name, () => (0, eval)('(function () {\n' + text + '\n})')());
    }
}
