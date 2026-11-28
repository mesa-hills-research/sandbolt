const types = ['Int8', 'Uint8', 'Uint8Clamped', 'Int16', 'Uint16', 'Int32', 'Uint32', 'Float16', 'Float32', 'Float64', 'BigInt64', 'BigUint64'];
const integerEdges = [-257, -256, -129, -128, -1, -0, 0, 1, 127, 128, 255, 256, 257, 0.49999999999999994,
    0.5, 0.5000000000000001, 1.5, 2.5, 3.5, 127.5, 254.5, 255.5, 2 ** 32, 2 ** 32 - 1, -(2 ** 32) - 1, 2 ** 31];
const floatEdges = [2 ** -24, 2 ** -25, 2 ** -14, 2 ** -24 + 2 ** -25, 65519.99999999999, 65520,
    1 + 2 ** -11, 1 + 3 * 2 ** -11, 1 + 2 ** -11 + 2 ** -52, 1 + 2 ** -11 - 2 ** -53,
    2 ** -149, 2 ** -150, 2 ** -126, 1 + 2 ** -24, 1 + 3 * 2 ** -24, 2 ** 128 - 2 ** 103];
const coerceEdges = [null, undefined, true, false, '103', '0x0101', '\u00a02\ufeff', 'nan', '2.5', '1_0'];
const numeric = [...numberEdges, ...integerEdges, ...floatEdges, ...floatEdges.map(x => -x), ...coerceEdges];
const bigint = [0n, 1n, -1n, 1n << 31n, 1n << 32n, 1n << 63n, -(1n << 63n) - 1n, 1n << 64n,
    (1n << 64n) - 1n, 1n << 200n, -(1n << 200n), true, false, '0x100', '-2147483648'];
const bytes = buffer => Array.from(new Uint8Array(buffer));
for (const type of types) {
    const ctor = globalThis[type + 'Array'];
    const isBig = type.startsWith('Big');
    const values = isBig ? bigint : numeric;
    for (let i = 0; i < values.length + count; i++) {
        const x = i < values.length ? values[i] : isBig
            ? BigInt(next()) * (1n << BigInt(int(81))) - BigInt(next())
            : i % 3 === 0 ? int(513) / 2 - 1 : randomNumber();
        const little = i % 2 === 0;
        const offset = 1 + (i % 7);
        check('typed.' + type, x, () => {
            const a = new ctor([x]);
            const b = new ctor(1);
            b[0] = x;
            return [a[0], b[0], ...(Number.isNaN(b[0]) ? [] : bytes(b.buffer))];
        });
        if (type === 'Uint8Clamped') continue;
        check('view.' + type, [x, offset, little], () => {
            const b = new ArrayBuffer(16);
            const v = new DataView(b);
            v['set' + type](offset, x, little);
            const a = [v['get' + type](offset, little), v['get' + type](offset, !little)];
            return !isBig && type.startsWith('Float') && typeof a[0] === 'number' && a[0] !== a[0]
                ? [a[0]] : [a, bytes(b)];
        });
    }
    check('typed.wrong-kind', type, () => new ctor([isBig ? 1 : 1n]));
    for (const offset of [-1, -0.5, 0, 1, 2, 2.7, 6, 7, 8, 9, Infinity, NaN, undefined]) {
        if (type === 'Uint8Clamped') continue;
        check('view.offset', [type, offset], () => {
            const b = new ArrayBuffer(16);
            const v = new DataView(b, 3, 8);
            v['set' + type](offset, isBig ? -7n : -7.25);
            return [v['get' + type](offset), bytes(b)];
        });
    }
}
for (const width of [16, 32, 64]) {
    const Float = globalThis['Float' + width + 'Array'];
    for (const fill of [0x01, 0x40, 0xff]) {
        check('typed.nan-copy', [width, fill], () => {
            const block = new ArrayBuffer(width / 8);
            const raw = new Uint8Array(block).fill(fill);
            const little = new Uint8Array(new Uint16Array([1]).buffer)[0] === 1;
            raw[little ? raw.length - 1 : 0] = 0x7f;
            if (width > 16) raw[little ? raw.length - 2 : 1] = width === 32 ? 0xc1 : 0xfc;
            const view = new Float(block);
            const viaSet = new Float(1);
            viaSet.set(view);
            return [view[0], bytes(block), bytes(new Float(view).buffer), bytes(view.slice().buffer), bytes(viaSet.buffer)];
        });
    }
}
for (const resize of [0, 1, 4, 8, 16]) {
    const input = ['resizable', resize];
    check('view.resize', input, () => {
        const buf = new ArrayBuffer(8, {maxByteLength: 16});
        const fixed = new DataView(buf, 2, 4);
        const tracking = new DataView(buf, 2);
        fixed.setUint16(0, 0xabcdef);
        buf.resize(resize);
        const read = fn => { try { return fn(); } catch (e) { return e.name; } };
        return [read(() => fixed.getUint8(0)), read(() => tracking.getUint8(0)), bytes(buf)];
    });
    check('view.resize-accessors', input, () => {
        const buf = new ArrayBuffer(8, {maxByteLength: 16});
        const fixed = new DataView(buf, 2, 4);
        const tracking = new DataView(buf, 2);
        buf.resize(resize);
        const read = fn => { try { return fn(); } catch (e) { return e.name; } };
        return [read(() => fixed.byteLength), read(() => fixed.byteOffset),
            read(() => tracking.byteLength), read(() => tracking.byteOffset)];
    });
}
