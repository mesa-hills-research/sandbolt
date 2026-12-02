// Compare each code point alone so neighboring characters cannot affect the mapping.
for (let first = shard * 4096, end = first + 4096; first < end; first += 64) {
    check('unicode.mapping', first, () => {
        const changes = [];
        for (let cp = first; cp < first + 64; cp++) {
            const s = String.fromCodePoint(cp);
            const map = [s.normalize('NFC'), s.normalize('NFD'), s.normalize('NFKC'), s.normalize('NFKD'),
                s.toUpperCase(), s.toLowerCase()];
            if (map.some(x => x !== s)) changes.push([cp, map]);
        }
        return changes;
    });
}
