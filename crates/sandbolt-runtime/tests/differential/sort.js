for (let i = 0; i < count + 17; i++) {
    const size = i < 17 ? [0, 1, 2, 3, 7, 15, 16, 17, 31, 32, 33, 63, 64, 65, 127, 255, 1025][i] : int(160);
    const input = new Array(size);
    for (let j = 0; j < size; j++) {
        if (i % 7 === 0 && j % 4 === 0) continue;
        if (i % 7 === 1 && j % 5 === 0) input[j] = undefined;
        else input[j] = [i % 7 === 2 ? size - j : i % 7 === 3 ? j : int(9) - 4, j];
    }
    const byKey = (a, b) => a[0] - b[0];
    const byKeyNaN = (a, b) => a[0] === b[0] ? NaN : byKey(a, b);
    check('sort.stable', input, () => input.slice().sort(byKey));
    check('sort.toSorted', input, () => [input.toSorted(byKeyNaN), input]);
    const primitive = input.map(x => x === undefined ? x : pick([x[0], String(x[0]), null, NaN, -0, '\ud800',
        randomText(int(5)), 'x', '1e31', 10]));
    check('sort.default', primitive, () => [primitive.slice().sort(), primitive.toSorted()]);
    const compare = (a, b) => ((a[0] - b[0]) % 3 + 3) % 3 - 1;
    check('sort.inconsistent', input, () => input.slice().sort(compare));
    check('sort.inconsistent', input, () => input.toSorted(compare));
    check('sort.inconsistent-invariants', input, () => {
        const sorted = input.slice().sort(compare);
        const copied = input.toSorted(compare);
        const hole = Symbol();
        const counts = a => {
            let holes = 0, undefineds = 0;
            const ids = Array(size).fill(0);
            for (let j = 0; j < a.length; j++) {
                const x = Object.prototype.hasOwnProperty.call(a, j) ? a[j] : hole;
                if (x === hole) holes++;
                else if (x === undefined) undefineds++;
                else ids[x[1]]++;
            }
            return [a.length, holes, undefineds, ids.join('')];
        };
        return [counts(input), counts(sorted), counts(copied)];
    });
}
for (const source of [
    '[1,2,3].sort(null)', '[1,2,3].toSorted(17)',
    '[2,1].sort(() => 1n)', '[2,1].toSorted(() => Symbol())',
    'Array.prototype.sort.call({0: 2, 2: 1, 4: undefined, length: 6}, (x,y) => x-y)',
    'Array.prototype.toSorted.call({0: 2, 2: 1, 4: undefined, length: 6}, (x,y) => x-y)',
    'Array.prototype.toSorted.call(Object.assign(Object.create({1: 2}), {0: 3, 2: 1, length: 4}))',
    'Array.prototype.sort.call(Object.freeze([2,1]))',
    'Array.prototype.toSorted.call(Object.freeze([2,1]))',
    'let log = []; const o = {get length(){log.push("length");return 3;}, get 0(){log.push(0);return "b";}, get 2(){log.push(2);return "a";}}; [Array.prototype.toSorted.call(o), log]',
    'let log = []; const a = [,2,undefined,1]; const r = a.sort((a,b) => {log.push(a === undefined || b === undefined);return a-b}); [r, log.some(Boolean)]'
]) check('sort.protocol', source, () => eval(source));
check('sort.inherited-write', null, () => {
    const receiver = Object.assign(Object.create({1: 2}), {0: 3, 2: 1, length: 4});
    const sorted = Array.prototype.sort.call(receiver);
    return [sorted === receiver, Object.hasOwn(sorted, 1), sorted[0], sorted[1], sorted[2]];
});
