const whitespace = '\u0009\u000a\u000b\u000c\u000d\u0020\u00a0\u1680\u2000\u2001\u2002' +
    '\u2003\u2004\u2005\u2006\u2007\u2008\u2009\u200a\u2028\u2029\u202f\u205f\u3000\ufeff';
const notWhitespace = '\u0000\u0085\u180e\u200b\u200c\u200d\u2060\ufffe\uffff';
for (const blank of [...whitespace, ...notWhitespace, whitespace, notWhitespace]) {
    for (const s of [blank, blank + ' a', 'a ' + blank, blank + ' a ' + blank]) {
        check('string.trim', s, () => [s.trim(), s.trimStart(), s.trimEnd(), s.trimLeft(), s.trimRight()]);
    }
}
const seeds = ['', 'a', 'AaBaa', 'ababa', '😀😀a😀', '\ud800😀\udfff', '\udfff\ud800', '\ud800\udfff',
    ' ÅÅa\u030a', 'α\u0315\u0300\u0345β', 'ΟΣ ΙΣ\u0301 ΑΣ. ΣΣ ΑΣa AΣ\u200d',
    'Iİıißẞi\u0307\u0327', '\u1e9b\u0323', '㍍①ﬀ\u2126', '\u1100\u1161\u11a8각', '𐐀𐐨𞤀𞤢'];
const patterns = ['', 'a', '[ab]+', '(a)?(b)', '(?<part>.)', '(?=a)', '^|$', '𐐀|😀', '\\p{Letter}+',
    '\\.','[\\uD800-\\uDFFF]', '[\\s\\S]', 'x(?<n>z)?', 'a{1,3}?'];
const swaps = ['', 'replaced', '\udfff', '$&', '[$`][$&][$\']', '$00/$0/$1/$2/$01/$12/$100',
    '[$<n>|$<part>|$<none>]', '$$$$&$&'];
function cases(s, i) {
    const n = pick([-Infinity, -100, -4.2, -2, -1, -0, 0, 1, 2, 2.9, s.length, s.length - 1, Infinity, NaN, undefined]);
    check('string.index', [s, n], () => [s.at(n), s.codePointAt(n), s.charAt(n), s.charCodeAt(n)]);
    check('string.well-formed', s, () => [s.isWellFormed(), s.toWellFormed()]);
    const filler = pick([undefined, '', 'x', 'abc', '😀\ud800', randomText(int(6))]);
    const width = pick([undefined, NaN, -Infinity, -3, 0, s.length, s.length + 1, s.length + 4.9, int(24)]);
    check('string.pad', [s, width, filler], () => [s.padStart(width, filler), s.padEnd(width, filler)]);
    const pat = int(3) ? pick(['', 'a', 'ab', '😀', '\ud800', '\u0301', undefined, s.slice(0, int(s.length + 1))])
        : randomText(int(4));
    const limit = pick([undefined, 0, 1, 2, 8, 2 ** 32, 2 ** 32 + 3, -1, NaN]);
    const repl = pick(swaps);
    check('string.split', [s, pat, limit], () => s.split(pat, limit));
    check('string.replace', [s, pat, repl], () => [s.replace(pat, repl), s.replaceAll(pat, repl)]);
    const pattern = pick(patterns);
    const flags = pick(['', 'g', 'd', 'gu', 'gy', 'u', 'y', 'v', 'gvi']);
    check('string.split-regexp', [s, pattern, flags, limit], () => s.split(new RegExp(pattern, flags), limit));
    check('string.replace-regexp', [s, pattern, flags, repl], () => s.replace(new RegExp(pattern, flags), repl));
    check('string.replace-all-regexp', [s, pattern, flags, repl], () => s.replaceAll(new RegExp(pattern, flags), repl));
    check('string.replace-function', [s, pattern, flags], () => {
        const log = [];
        const replaced = s.replace(new RegExp(pattern, flags), (...args) => { log.push(args); return '$&'; });
        return [replaced, log];
    });
    if (i < seeds.length || i % 5 === 0) {
        check('string.normalize', s, () => [s.normalize(), s.normalize('NFD'), s.normalize('NFKC'), s.normalize('NFKD')]);
        check('string.case', s, () => [s.toUpperCase(), s.toLowerCase()]);
    }
}
for (let i = 0; i < count + seeds.length; i++) cases(i < seeds.length ? seeds[i] : randomText(int(40)), i);
for (const form of [null, 'nfc', 'nFd', 'NFK', 'NFC\0', ' NFC', {}, {}, 7]) {
    check('string.normalize-form', form, () => 'a\u0301'.normalize(form));
}
