const exact = ['abs', 'floor', 'ceil', 'round', 'trunc', 'sign', 'fround', 'f16round', 'clz32', 'sqrt'];
const approx = ['acos', 'acosh', 'asin', 'asinh', 'atan', 'atanh', 'cbrt', 'cos', 'cosh', 'exp', 'expm1',
    'log', 'log1p', 'log2', 'log10', 'sin', 'sinh', 'tan', 'tanh'];
const mathEdges = [...numberEdges, -2, 2, 3, -3, -0.9999999999999999, 0.9999999999999999,
    -1.0000000000000002, 1.0000000000000002, 0.49999999999999994, -0.49999999999999994,
    2 ** -150, 2 ** -149, 2 ** -126, 1 + 2 ** -24, 1 + 2 ** -11, 2 ** 32 - 1, 2 ** 32,
    number(0x3ff00000, 1), number(0xbfefffff, 0xffffffff), Math.PI, Math.PI / 2, 709.782712893384,
    -745.1332191019411];
const atanhEdges = [number(0x3fccafa2, 0xb0319856), number(0x3fbd98fb, 0xdae3824b), number(0x3f7fe841, 0xa47b9fbe)];
for (const x of atanhEdges) {
    check('~atanh', x, () => Math.atanh(x));
    check('~atanh', -x, () => Math.atanh(-x));
}
for (let i = 0; i < count; i++) {
    const x = number((next() & 0x800fffff) | (980 + int(43)) << 20, next());
    check('~atanh', x, () => Math.atanh(x));
}
for (const op of [...exact, ...approx, 'min', 'max', 'imul', 'atan2', 'pow', 'hypot']) {
    const label = (approx.includes(op) || ['atan2', 'pow', 'hypot'].includes(op) ? '~' : '') + op;
    check(label, [], () => Math[op]());
    check(label, 'coerce', () => Math[op]({valueOf() { return '0.125'; }}, '2'));
    check(label, 'bigint', () => Math[op](1n, 2));
    const unary = exact.includes(op) || approx.includes(op);
    for (let i = 0; i < count + mathEdges.length; i++) {
        const x = i < mathEdges.length ? mathEdges[i] : i % 4 === 0 ? randomNumber()
            : i % 4 === 1 ? next() / 0x80000000 - 1
            : i % 4 === 2 ? number((next() & 0x800fffff) | (int(20) + 1013) << 20, next())
            : number((next() & 0x800fffff) | int(30) << 20, next());
        if (unary) check(label, x, () => Math[op](x));
        else {
            const y = i < mathEdges.length ? mathEdges[(i * 7 + 3) % mathEdges.length]
                : i % 3 === 0 ? randomNumber() : i % 3 === 1 ? x * (1 + int(17)) / 13 : int(8193) - 4096;
            const args = op === 'hypot' || op === 'max' || op === 'min' ? [x, y, x / 8, -y / 8] : [x, y];
            check(label, args, () => Math[op](...args));
        }
    }
}
for (const op of ['min', 'max', 'imul', 'atan2', 'pow', 'hypot']) {
    const label = (['atan2', 'pow', 'hypot'].includes(op) ? '~' : '') + op;
    for (const a of [0, -0, -1, 1, -2, 2, NaN, Infinity, -Infinity]) {
        for (const b of [0, -0, -1, 1, -2, 2, NaN, Infinity, -Infinity, 0.5, -0.5]) {
            check(label, [a, b], () => Math[op](a, b));
        }
    }
}
for (const op of ['E', 'LN10', 'LN2', 'LOG10E', 'LOG2E', 'PI', 'SQRT1_2', 'SQRT2']) {
    check('math.constant', op, () => Math[op]);
}
check('math.random-range', 4096, () => {
    for (let i = 0; i < 4096; i++) {
        const x = Math.random();
        if (!(typeof x === 'number' && x >= 0 && x < 1)) return false;
    }
    return true;
});
for (const xs of [[], [0], [-0], [0, -0], [Infinity, -Infinity], [NaN, Infinity], [Infinity, 1],
    [1e100, 1, -1e100], [1, 2 ** -53, Number.MIN_VALUE], [Number.MAX_VALUE, Number.MAX_VALUE, -Number.MAX_VALUE],
    [Number.MIN_VALUE, Number.MIN_VALUE], [1n], [1, '2'], null, 'abc']) {
    check('math.sumPrecise', xs, () => Math.sumPrecise(xs));
}
for (let i = 0; i < count; i++) {
    const a = randomFloat(i), b = randomFloat(i + 1), c = randomFloat(i + 2);
    const xs = [a, -b, c, -c, b, -a, b, a, 1];
    check('math.sumPrecise', xs, () => Math.sumPrecise(xs));
}
