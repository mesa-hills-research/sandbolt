const day = 86400000;
const dateEdges = [0, -1, 1, -day, day, 8.64e15, -8.64e15, 8.64e15 + 1, -8.64e15 - 1,
    0.999, -0.999, NaN, Infinity, -Infinity, -2524521600000, -2208988800000, 4102444800000,
    // UTC transition instants from New York, Paris, Lord Howe and Apia.
    ...[1710054000000, 1730613600000, 1711846800000, 1729990800000, 1712415600000, 1728142200000,
        1325239200000].flatMap(t => [t - 3600000, t - 1, t, t + 1, t + 3600000])];
const fields = ['getFullYear', 'getMonth', 'getDate', 'getDay', 'getHours', 'getMinutes', 'getSeconds', 'getMilliseconds'];
const localParts = date => fields.map(name => date[name]());
const utcParts = date => fields.map(name => date[name.replace('get', 'getUTC')]());
function localString(date) {
    return date.toString().replace(/ \([^()]*\)$/, '');
}
for (let i = 0; i < count + dateEdges.length; i++) {
    const t = i < dateEdges.length ? dateEdges[i] : 946684800000 + int(13000) * day + int(day);
    check('date.toISOString', t, () => new Date(t).toISOString());
    check('date.toUTCString', t, () => new Date(t).toUTCString());
    check('date.toString', t, () => new Date(t).toString());
    check('date.local-string', t, () => localString(new Date(t)));
    check('date.get', t, () => {
        const d = new Date(t);
        return [d.valueOf(), d.getTime(), ...utcParts(d), ...localParts(d), d.getYear()];
    });
    check('date.offset', t, () => {
        const d = new Date(t);
        const actual = d.getTimezoneOffset();
        let days = d.getUTCDay() - d.getDay();
        if (days > 1) days -= 7;
        if (days < -1) days += 7;
        const seconds = days * 86400 + (d.getUTCHours() - d.getHours()) * 3600
            + (d.getUTCMinutes() - d.getMinutes()) * 60 + d.getUTCSeconds() - d.getSeconds();
        return [actual, Object.is(actual, seconds / 60)];
    });
    const y = pick([int(130) - 20, 1900 + int(160), 2000 + int(40)]);
    const args = [y, int(30) - 9, int(50) - 8, int(45) - 10, int(109) - 20,
        int(128) - 50, int(2400) - 700].slice(0, 1 + int(7));
    check('date.UTC', args, () => Date.UTC(...args));
    check('date.construct-local', args, () => new Date(...args).getTime());
    const setter = pick(['FullYear', 'Month', 'Date', 'Hours', 'Minutes', 'Seconds', 'Milliseconds']);
    const setArgs = pick([[y, int(12), 1 + int(31)], [int(4500) - 1500], [NaN], [Infinity], []]);
    for (const prefix of ['set', 'setUTC']) {
        check('date.' + prefix + setter, [t, setArgs], () => {
            const d = new Date(t);
            const r = d[prefix + setter](...setArgs);
            return [r, d.getTime()];
        });
    }
    if (Number.isFinite(t) && Math.abs(t) <= 8.64e15) {
        check('date.round-trip-iso', t, () => {
            const d = new Date(t);
            return Date.parse(d.toISOString()) === d.getTime();
        });
        check('date.round-trip-text', t, () => {
            const d = new Date(t);
            return [Date.parse(d.toUTCString()), Date.parse(d.toString())];
        });
    }
}

const two = n => ('0' + n).slice(-2);
const three = n => ('00' + n).slice(-3);
for (let i = 0; i < count; i++) {
    const y = 1900 + int(170);
    const d = y + '-' + two(1 + int(12)) + '-' + two(1 + int(28));
    const time = two(int(24)) + ':' + two(int(60)) + ':' + two(int(60)) + '.' + three(int(1000));
    const off = pick(['Z', '+00:00', '', '-04:00', '+05:45', '-03:30', '+13:45']);
    const iso = pick([d, d.slice(0, 7), d.slice(0, 4), d + 'T' + time + off]);
    check('date.iso', iso, () => Date.parse(iso));
    const fallback = pick([d + ' ' + time, d.replaceAll('-', '/'), d + ' / ' + time, two(1 + int(12)) + '/' + two(1 + int(28)) + '/' + y]);
    check('date.fallback', fallback, () => Date.parse(fallback));
}
for (const s of ['0000', '0099-01', '2020-02-29', '-000001-01-01', '+000000-01-01',
    '+275760-09-13T00:00:00.000Z', '-271821-04-20T00:00:00.000Z', '+275760-09-13T00:00:00.001Z',
    '0000-01-01T24:00:00.000Z', '2020-04-03T24:00Z', '2024-03-10T02:30:00', '2024-11-03T01:30:00',
    '2024-03-31T02:15:00', '2024-10-27T02:15:00', '2024-04-07T01:45:00', '2024-10-06T02:15:00']) {
    check('date.iso', s, () => Date.parse(s));
}
for (const s of ['2020-00-10', '2020-13-10', '2020-01-00', '2020-01-32',
    '2020-01-01T24:01Z', '2020-01-01T00:00:60Z', '2020-01-01T00:00:00+24:00',
    '2020-01-01T00:00:00-00:60']) check('date.invalid-iso', s, () => Number.isNaN(Date.parse(s)));
for (const s of ['', ' ', 'now', '-000000-01-01', '2020-02-31', '2020-04-31', '2020-01-01T00:00.000Z',
    'Thu, 01 Jan 1970 00:00:00 GMT', 'Thu Jan 01 1970 14:30:00 GMT+1430 (GMT)',
    'Fri, 31 Dec 1999 23:59:59 PST', '31 December 99 UTC', '31-Dec-1999 GMT',
    '1', '05', '12', '13', '49', '50', '1970/1/1', '01/02/03', 'Wed Jan 1 2020 1:02 pm',
    '2020-01-01 00:00:00.123456Z', '2020-1-2T00:00Z', '2020-01-01t00:00z',
    '2020-01-01T00:00:00+0545', '2020-01-01T12:00:00.1Z', '2020-01-01T12:00:00.01Z']) {
    check('date.fallback', s, () => Date.parse(s));
}
for (const args of [[0], [99, 0, 1], [2000, -14, 0, 24, 60, 60, 1000], [2000, undefined], [NaN], [],
    [275760, 8, 13], [-271821, 3, 20], [2024, 2, 10, 2, 30], [2024, 10, 3, 1, 30],
    [2024, 3, 7, 1, 45], [2024, 9, 6, 2, 15]]) {
    check('date.UTC', args, () => Date.UTC(...args));
    check('date.construct-local', args, () => args.length === 0 ? 'current time' : new Date(...args).getTime());
}
for (const t of dateEdges) {
    check('date.setTime', t, () => new Date(0).setTime(t));
    check('date.setYear', t, () => new Date(NaN).setYear(t));
}
