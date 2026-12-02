const widths = [0, 1, 2, 7, 15, 16, 23, 24, 31, 32, 33, 52, 53, 54, 63, 64, 65,
    95, 96, 97, 127, 128, 129, 255, 256, 257, 511, 512, 513, 1023, 1024, 1025, 2048, 4096];
function magnitude(width) {
    if (width === 0) return 0n;
    const h = (width - 1) % 32;
    const high = next() >>> (32 - h);
    let s = hex(h === 0 ? 1 : high | (1 << h), 8);
    for (let i = 32; i < width; i += 32) s += hex(next(), 8);
    return BigInt('0x' + s);
}
const signed = x => int(2) === 0 ? x : -x;
function nearbyLimb() {
    const width = pick(widths) + int(5) - 2;
    return width > 0 ? width : 0;
}
function operand(i) {
    const width = i % 3 ? nearbyLimb() : int(4097);
    return signed(i % 7 === 0 ? (1n << BigInt(width)) + BigInt(int(7) - 3) : magnitude(width));
}
const edges = [0n, 1n, -1n, ...widths.slice(1).flatMap(n => {
    const p = 1n << BigInt(n);
    return [p - 1n, p, p + 1n, 1n - p, -p, -1n - p];
})];
for (let i = 0; i < count + edges.length; i++) {
    const a = i < edges.length ? edges[i] : operand(i);
    const b = i % 13 === 0 ? 0n : i % 17 === 0 ? a : i % 19 === 0 ? -a
        : i % 2 ? signed(magnitude(int(192))) : operand(i + 1);
    const shift = i % 4 === 0 ? int(97) - 48 : int(8193) - 4096;
    const k = BigInt(shift);
    const radix = 2 + (i % 35);
    const width = i % 2 ? pick(widths) : int(4097);
    const power = BigInt(int(i % 4 ? 11 : 23));
    const n = i % 3 === 0 ? randomFloat(i) : i % 3 === 1 ? Number(a) : Number(a) + int(5) - 2;
    check('bigint.arithmetic', [a, b], () => [a + b, a - b, a * b, -a]);
    check('bigint.divrem', [a, b], () => [a / b, a % b]);
    check('bigint.pow', [a, power], () => a ** power);
    check('bigint.bitwise', [a, b], () => [a & b, a | b, a ^ b, ~a]);
    check('bigint.shift', [a, shift], () => [a << k, a >> k]);
    check('bigint.width', [width, a], () => [BigInt.asIntN(width, a), BigInt.asUintN(width, a)]);
    check('bigint.radix', [a, radix], () => a.toString(radix));
    check('bigint.compare', [a, b], () => [a == b, a === b, a != b, a !== b, a < b, a <= b, a > b, a >= b]);
    check('bigint.compare-number', [a, n], () => [a == n, a === n, a < n, a > n, a <= n, a >= n,
        n == a, n === a, n < a, n > a, n <= a, n >= a, a != n, a !== n]);
    check('bigint.from-number', n, () => BigInt(n));
    check('bigint.from-string', a, () => BigInt('\u00a0' + a + '\ufeff'));
    check('bigint.update', a, () => { let x = a; return [x++, x--, ++x, --x]; });
}
for (const a of ['', ' ', '-0', '+0012', '0x1ff', '0O713', '0b001', '0b2', '0x', '0o9', '+0x1', '-0b1',
    '1e3', '1.0', '1_000', 'Infinity', 'NaN', '１', '\u00851', '\u180e1', '3\0', '\ud800',
    '0x' + 'f'.repeat(257), '0b' + '1001'.repeat(513), '0o' + '76420153'.repeat(129)]) {
    check('bigint.from-string', a, () => BigInt(a));
    check('bigint.compare-string', a, () => [12n == a, 12n < a, 12n <= a, a > 12n, a >= 12n]);
}
for (const n of [-Infinity, -2, -1, -0.5, -0, NaN, 2.75, 2 ** 53, Infinity]) {
    check('bigint.asIntN', n, () => BigInt.asIntN(n, -7n));
    check('bigint.asUintN', n, () => BigInt.asUintN(n, 7n));
    check('bigint.radix-error', n, () => (7n).toString(n));
}
for (const op of ['+', '-', '*', '/', '%', '**', '&', '|', '^', '<<', '>>', '>>>']) {
    check('bigint.mixed-error', op, () => eval('1n ' + op + ' 2'));
    check('bigint.mixed-error', op, () => eval('1 ' + op + ' 2n'));
}
for (const source of ['+1n', 'new BigInt(1)', 'BigInt()', 'BigInt(null)', 'BigInt(Symbol())', '0n / 0n',
    '4n % 0n', '4n ** -1n', '1n >>> 1n', 'BigInt.asIntN(5, 7)', 'BigInt.asUintN(5, 7)',
    'BigInt({valueOf() { return 4.5; }})', 'BigInt({toString() {return "7";}})', 'BigInt(true)',
    '1n >> (1n << 96n)', '-1n >> (1n << 96n)', '0n << (1n << 96n)']) {
    check('bigint.exception', source, () => eval(source));
}
