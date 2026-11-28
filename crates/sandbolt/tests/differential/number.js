const formatEdges = [0, 1, 2, 17, 20, 21, 50, 99, 100, 101, -1, NaN, Infinity, undefined, 2.5];
const asciiDigits = '0123456789abcdefghijklmnopqrstuvwxyz';

// Check the exact rounding interval and the next coarser digit grid.
function shortestRadix(n, radix, text) {
    if (n !== n) return text === 'NaN';
    if (n === 0) return text === '0';
    if (n === Infinity || n === -Infinity) return text === (n < 0 ? '-Infinity' : 'Infinity');
    if (n < 0) {
        if (text[0] !== '-') return false;
        text = text.slice(1);
        n = -n;
    }
    const pieces = text.split('.');
    if (pieces.length > 2 || pieces.some(p => p.length === 0) || /^0[0-9a-z]/.test(text)) return false;
    const base = BigInt(radix);
    let significand = 0n;
    for (const c of pieces.join('')) {
        const digit = asciiDigits.indexOf(c);
        if (digit < 0 || digit >= radix) return false;
        significand = significand * base + BigInt(digit);
    }
    if (significand === 0n) return false;
    let shift = -(pieces[1]?.length ?? 0);
    while (significand % base === 0n) {
        significand /= base;
        shift++;
    }
    bits.setFloat64(0, n);
    const hi = bits.getUint32(0), lo = bits.getUint32(4);
    const exponent = hi >>> 20;
    const mantissa = (exponent ? 1n << 52n : 0n) + (BigInt(hi & 0xfffff) << 32n) + BigInt(lo);
    const binaryShift = (exponent || 1) - 1077;
    const mid = mantissa * 4n;
    const low = mid - (exponent > 1 && mantissa === 1n << 52n ? 1n : 2n);
    const high = mid + 2n;
    const even = (mantissa & 1n) === 0n;
    function hits(m, p) {
        let a = m * base ** BigInt(p < 0 ? 0 : p);
        let b = base ** BigInt(p < 0 ? -p : 0);
        if (binaryShift < 0) a <<= BigInt(-binaryShift);
        else b <<= BigInt(binaryShift);
        return (even ? a >= low * b : a > low * b) && (even ? a <= high * b : a < high * b);
    }
    return hits(significand, shift) && (significand < base ||
        !hits(significand / base, shift + 1) && !hits(significand / base + 1n, shift + 1));
}
function nonDecimal(value, radix) {
    check('number.radix', [value, radix], () => {
        const text = value.toString(radix);
        return [text, shortestRadix(value, radix, text)];
    });
}
const formatValues = [...numberEdges, 1e-7, 1e-6, 1e20, 1e21, 1.005, 2.55, 2.4499999999999997,
    ...[0, 1, 2, 7, 15, 1023, 1048575].flatMap(n => [n + 0.125, -(n + 0.125), n + 0.5, -(n + 0.5)])];
function formatInput(i) {
    if (i % 7 === 0) return number(next() & 0x800fffff, next());
    if (i % 7 === 1) {
        const exponent = 1 + int(2046);
        const step = int(7) - 3;
        const sign = next() & 0x80000000;
        return number((exponent << 20) + (step < 0 ? -1 : 0) + sign, step >>> 0);
    }
    return randomNumber();
}
for (let i = 0; i < count + formatValues.length; i++) {
    const n = i < formatValues.length ? formatValues[i] : formatInput(i);
    const digits = i < formatValues.length ? formatEdges[i % formatEdges.length]
        : i % 4 ? int(101) : pick(formatEdges);
    const radix = 2 + (i % 35);
    check('number.decimal', n, () => [n.toString(), n.toString(10), '' + n, `${n}`]);
    if (radix !== 10) nonDecimal(n, radix);
    check('number.radix-small', [i, radix], () => (i - 128).toString(radix));
    check('number.toFixed', [n, digits], () => n.toFixed(digits));
    check('number.toPrecision', [n, digits], () => n.toPrecision(digits));
    check('number.toExponential', [n, digits], () => n.toExponential(digits));
}
for (const r of [0, 1, 2.9, 36.5, 37, Infinity, NaN, '0x10', {}, null, undefined]) {
    for (const n of [1, NaN, Infinity]) check('number.radix-error', [n, r], () => n.toString(r));
}

const parseEdges = ['', ' ', '+', '.', '1.', '1.2.3', ' -0 ', '-0e9999999', '-1e-9999999',
    '1e+9999999', '1e', '-1e+', '1e1_0', '-0x1', '+0x1', '0x', '0x1p4', '0b101', '0o777',
    '0o78', '071', '071_1', '08_1', '07e2', '0_7', '1_000', '1\0tail', '3é', '−3', '１２',
    'Infinity', '-InfinityTail', '+Infinity', 'INFINITY', 'inf', 'NaN', 'null', 'undefined',
    '1.7976931348623157e308', '1.7976931348623159e308',
    '2.2250738585072011e-308', '2.2250738585072012e-308', '4.9406564584124654e-324',
    '2.4703282292062327e-324', '2.4703282292062328e-324', '7.410984687618698e-324', '7.410984687618699e-324',
    '9007199254740993', '9007199254740995',
    '1.00000000000000011102230246251565404236316680908203125',
    '1.00000000000000033306690738754696212708950042724609375'];
function sequence(length, radix) {
    let s = '';
    for (let i = 0; i < length; i++) s += asciiDigits[int(radix)];
    return s;
}
function randomNumericText(i) {
    const sign = pick(['+', '-', '', '']);
    const len = i % 31 === 0 ? 300 : 1 + int(32);
    switch (i % 8) {
    case 0: return sign + sequence(len, 10) + '.' + sequence(len, 10) + 'e' + (int(800) - 400);
    case 1: return sign + sequence(len, 10) + 'e' + (int(350) - 340);
    case 2: return sign + pick(['0x', '0X']) + sequence(len, 16);
    case 3: return sign + pick(['0b', '0B']) + sequence(len, 2);
    case 4: return sign + pick(['0o', '0O']) + sequence(len, 8);
    case 5: return sign + sequence(len, 2 + int(35));
    case 6: {
        const places = 2 + int(66);
        const odd = (1n << 53n) + 2n * BigInt(next()) + 1n;
        return sign + odd * 5n ** BigInt(places) + 'e-' + places;
    }
    default: return sign + sequence(len, 10) + pick(['x', '\0tail', 'é', '\u180e', ':', '_0', '.e-1']);
    }
}
function longDecimal(text) {
    const match = /^[\s+-]*([0-9]*\.?[0-9]+)/.exec(text);
    return match !== null && match[1].replace('.', '').replace(/^0+|0+$/g, '').length > 20;
}
function parse(text, radix) {
    const decimal = longDecimal(text) ? '-long' : '';
    const r = radix >> 0;
    const approx = r >= 2 && r <= 36 && ![2, 4, 8, 10, 16, 32].includes(r);
    check('number.Number' + decimal, text, () => Number(text));
    check('number.parseFloat' + decimal, text, () => parseFloat(text));
    check('number.parseInt' + (approx ? '-approx' : r === 0 || r === 10 ? decimal : ''), [text, radix], () => parseInt(text, radix));
}
for (let i = 0; i < count + parseEdges.length; i++) {
    const s = i < parseEdges.length ? parseEdges[i] : randomNumericText(i);
    const radix = i % 5 === 0 ? 2 + int(35) : pick([undefined, 0, 1, 2, 8, 10, 16, 36, 37, NaN, 2 ** 32 + 16]);
    parse(s, radix);
    if (i % 3 === 0) parse(pick([' ', '\n', '\u2028', '\ufeff', '\u0085', '\u00a0']) + s + pick([' ', '', '\u3000']), radix);
    if (i < parseEdges.length || /^[+-]?[0-9.]/.test(s)) {
        check('number.literal' + (longDecimal(s) ? '-long' : ''), s, () => eval('(' + s + ')'));
    }
}
for (let exp = -325; exp <= 309; exp++) {
    const s = '1e' + exp;
    parse(s, 10);
    check('number.literal', s, () => eval(s));
    check('number.power10-format', s, () => String(Number(s)));
}
for (let exp = -1074; exp <= 1023; exp++) {
    const n = exp < -1022 ? nSubnormal(exp) : number((exp + 1023) << 20, 0);
    check('number.power2-format', n, () => [String(n), n.toExponential()]);
    nonDecimal(n, [3, 5, 7, 11, 36][(exp + 1074) % 5]);
}
function nSubnormal(exp) {
    const bit = exp + 1074;
    return bit >= 32 ? number(1 << (bit - 32), 0) : number(0, 1 << bit);
}
for (const text of ['123_456_789', '1.2_50e+0_1', '0xFF_ff', '0o7_3', '0b1_0', '.9_1', '07_1',
    '08e2', '0_8', '0b_1', '0x_1', '1__0', '1_', '1._1', '1e_1', '01.2']) {
    check('number.literal', text, () => eval(text));
    check('number.strict-literal', text, () => eval('"use strict"; ' + text));
}
