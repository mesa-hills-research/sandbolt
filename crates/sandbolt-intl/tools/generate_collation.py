#!/usr/bin/env python3
"""Compile CLDR collation weights, contexts and locale rules."""

import argparse
from bisect import bisect_right
from collections import defaultdict
from functools import cache
import hashlib
from pathlib import Path
import re
import struct
import sys
from zipfile import ZipFile

# Python's -I omits the script directory.
sys.path.insert(0, str(Path(__file__).resolve().parent))
from generate import Cldr, SHA256, VERSION, literal, rows, tag

STEP = 1 << 20
COMMON = (0, 0x2000, 0x200, 0, 0)
UCD_SHA256 = '0736451de439ae7baf1425136617da495e09ee5afbe6e394374db7009ea08950'
ZERO = (0, 0, 0, 0, 0)
HAN_START = 0x820202
HAN_REF = 0x1000000
IMPLICIT = 0xd00000
STROKE_TOKEN = 0x9fff00
STROKE_SHIFT = 25
PATTERN_SPACE = frozenset('\t\n\v\f\r \x85\u200e\u200f\u2028\u2029')


def weight(text, size):
    return int(text.replace(' ', '').ljust(size * 2, '0'), 16)


def implicit(cp, unified):
    if any(lo <= cp <= hi for lo, hi in unified):
        core = 0x4e00 <= cp <= 0x9fff or 0xfa0e <= cp <= 0xfa29
        return 0x830000 + cp + (0 if core else 0x110000)
    return IMPLICIT + cp


class UnicodeData:
    def __init__(self, text):
        self.classes = {}
        self.decomposition = {}
        self.digits = []
        for line in text.splitlines():
            cp, _, category, cls, _, dec, decimal, *_ = line.split(';')
            if category == 'Nd' and decimal == '0':
                self.digits.append(int(cp, 16))
            char = chr(int(cp, 16))
            if cls != '0':
                self.classes[char] = int(cls)
            if dec and not dec.startswith('<'):
                self.decomposition[char] = ''.join(chr(int(p, 16)) for p in dec.split())

    def combining(self, char):
        return self.classes.get(char, 0)

    @cache
    def decompose(self, char):
        cp = ord(char)
        if 0xac00 <= cp <= 0xd7a3:
            index = cp - 0xac00
            trailing = index % 28
            return chr(0x1100 + index // 588) + chr(0x1161 + index % 588 // 28) + (
                chr(0x11a7 + trailing) if trailing else '')
        if char in self.decomposition:
            return ''.join(map(self.decompose, self.decomposition[char]))
        return char

    @cache
    def nfd(self, text):
        out = []
        marks = []
        for point in ''.join(map(self.decompose, text)):
            if self.combining(point):
                marks.append(point)
            else:
                out.extend(sorted(marks, key=self.combining))
                marks.clear()
                out.append(point)
        out.extend(sorted(marks, key=self.combining))
        return ''.join(out)


def pack24(n):
    return n.to_bytes(3, 'little')


class Root:
    def __init__(self, text, ucd):
        self.ucd = ucd
        self.mapping = {}
        source_mapping = {}
        self.radicals = {}
        self.position_keys = {}
        self.positions = {}
        self.groups = {0x020000: 'fixed-start', HAN_START: 'Hani',
                       IMPLICIT: 'implicit', 0xeffd00: 'fixed-end'}
        self.digits = ucd.digits
        script_order = {}
        for line in text.splitlines():
            fields = line.strip('[]').split()
            if line.startswith('[radical ') and ':' in line:
                for m in re.finditer(r'(.)-(.)|(.)', line.split(':', 1)[1][:-1]):
                    a = ord(m[1] or m[3])
                    b = ord(m[2]) if m[2] else a
                    for cp in range(a, b + 1):
                        assert cp not in self.radicals
                        self.radicals[cp] = len(self.radicals)
            if line.startswith('[Unified_Ideograph '):
                self.unified = [tuple(int(v, 16) for v in r.split('..')) for r in fields[1:]]
                self.unified = [(r[0], r[-1]) for r in self.unified]
            if line.startswith(('[top_byte ', '[top_byte\t')):
                lead = int(fields[1], 16)
                names = fields[2:fields.index(']')] if ']' in fields else fields[2:]
                script_order[lead] = iter(n for n in names if len(n) == 4 and n[0].isupper())
            if m := re.match(r'^\[((?:first|last) [^\[]+) \[([^\]]+)\]\]', line):
                if 'X' not in m[2]:
                    self.positions[m[1]] = self.element(m[2])
                if cp := re.search(r'# U\+([0-9A-F]+)', line):
                    self.position_keys[m[1]] = chr(int(cp[1], 16))
            if not re.match(r'^[A-F0-9]{4}', line):
                continue
            body, _, comment = line.partition('#')
            key, val = body.split(';')
            prefix, _, key = key.rpartition('|')
            key = ''.join(chr(int(cp, 16)) for cp in key.split())
            prefix = ''.join(chr(int(cp, 16)) for cp in prefix.split())
            ces = tuple(self.element(ce) for ce in re.findall(r'\[([^\]]*)\]', val))
            self.mapping[prefix, key] = ces
            original = re.findall(r'\[([A-F0-9]{4})\.([A-F0-9]{4})\.([A-F0-9]{4})\]', comment)
            source_mapping[prefix, key] = [(int(p, 16), int(s, 16), int(t, 16)) for p,s,t in original]
            if key.startswith('\ufdd1') and 'first primary' in comment:
                p = ces[0][0]
                first = comment.strip().split()[0]
                # Multiple script groups can share a lead byte. Their boundary rows
                # occur in the same order as the names in the lead-byte header.
                if first in ('SPACE', 'PUNCTUATION', 'SYMBOL', 'CURRENCY', 'DIGIT'):
                    self.groups[p] = first.lower()
                elif first not in ('HAN', 'unassigned'):
                    if name := next(script_order[p >> 16], None):
                        self.groups[p] = 'Kana' if name in ('Hira', 'Hrkt', 'Kana') else name
        self.mapping = {key: self.original_elements(ces, source_mapping[key])
                        for key, ces in self.mapping.items()}
        for pos, ch in self.position_keys.items():
            mapped = self.mapping.get(('', ch))
            if mapped and len(mapped) == 1:
                self.positions[pos] = mapped[0]
        self.positions['first primary ignorable'] = self.mapping['', '\u0332'][0]
        self.positions['last primary ignorable'] = self.mapping['l', '\u00b7'][0]
        assert len(self.radicals) == sum(hi-lo+1 for lo, hi in self.unified)
        self.positions['last regular'] = (HAN_START, *COMMON[1:])
        self.positions['first implicit'] = (IMPLICIT, *COMMON[1:])
        self.positions['last implicit'] = (IMPLICIT + 0x10ffff, *COMMON[1:])
        self.digits = sorted(set(self.digits))
        self.group_bounds = sorted(self.groups)
        nfd = self.ucd.nfd
        self.normalized = {}
        for (prefix, text), ces in sorted(self.mapping.items(), key=lambda row: nfd(row[0][1]) != row[0][1]):
            # Keep the explicit mapping for the already-decomposed spelling.
            self.normalized.setdefault((nfd(prefix), nfd(text)), ces)
        self.mapping = {key: ces for key, ces in self.mapping.items()
                        if nfd(key[1]) == key[1] and nfd(key[0]) == key[0]
                        and not key[1].startswith(('\ufdd0', '\ufdd1'))}
        self.max_len = max(len(k) for _, k in self.mapping)

    @staticmethod
    def original_elements(frac, original):
        # FractionalUCA combines some weights (for example the sharp S's
        # middle secondary) and adds case bits to tertiary weights. The root
        # fixtures use the original secondary and tertiary streams in the
        # comments. Keep those levels and use the fractional primary order.
        primary = iter(p for p, *_ in frac if p)
        out = []
        i = 0
        while i < len(original):
            p, s, t = original[i]
            i += 1
            if 0xfb00 <= p < 0xfc00:
                assert original[i][0] & 0x8000, original
                i += 1
            if p:
                p = next(primary, None)
                if p is None:
                    break
            case = 2 if t in {8, 9, 10, 11, 12, 14, 17, 18, 29} else 0
            out.append((p, s << 8, t << 8, case, 0))
        else:
            if out and next(primary, None) is None:
                return tuple(out)
        return tuple((p, s if s != 0x500 else COMMON[1], t if t != 0x500 else COMMON[2], c, q)
                     for p, s, t, c, q in frac)

    def element(self, text):
        if text.startswith('U+'):
            ref, *parts = text.split(',')
            cp = int(ref[2:], 16)
            if ('', chr(cp)) in self.mapping:
                (p, s, t, c, q), = self.mapping['', chr(cp)]
            else:
                assert any(lo <= cp <= hi for lo, hi in self.unified), ref
                p, s, t, c, q = HAN_REF + cp, *COMMON[1:]
            if len(parts) == 2:
                s = weight(parts.pop(0).strip(), 2)
            if parts:
                t = weight(parts[0].strip(), 2)
                c, t = t >> 14, t & 0x3fff
        else:
            a, b, d = map(str.strip, text.split(','))
            p, s, t = weight(a, 3), weight(b, 2), weight(d, 2)
            c, t, q = t >> 14, t & 0x3fff, 0
        return p, s, t, c, q

    def ce(self, cp):
        p = implicit(cp, self.unified)
        if p < IMPLICIT:
            p = HAN_REF + cp
        return (p, *COMMON[1:]),

    def lookup(self, s, overlay, contexts):
        ces = []
        pos = 0
        while pos < len(s):
            for size in range(min(len(s) - pos, max(self.max_len, 18)), 0, -1):
                segment = s[pos:pos+size]
                for prefix in contexts.get(segment, ()):
                    if s[:pos].endswith(prefix):
                        found = overlay.get((prefix, segment)) or self.normalized.get((prefix, segment))
                        if found:
                            break
                else:
                    found = overlay.get(('', segment)) or self.normalized.get(('', segment))
                if found:
                    ces.extend(found)
                    pos += size
                    break
            else:
                ces.extend(self.ce(ord(s[pos])))
                pos += 1
        return tuple(ces)


class RuleText:
    """Read CLDR punctuation separately from operand text."""

    syntax = frozenset('&<=>[]|/#*+-!;,@')

    def __init__(self, text):
        self.text = text
        self.i = 0

    def whitespace(self):
        while self.i < len(self.text):
            ch = self.text[self.i]
            if ch == '#':
                end = self.text.find('\n', self.i)
                self.i = len(self.text) if end == -1 else end
            elif ch in PATTERN_SPACE:
                self.i += 1
            else:
                break

    def peek(self):
        self.whitespace()
        return self.text[self.i:self.i+1]

    def take(self, ch):
        if self.peek() == ch:
            self.i += 1
            return True
        return False

    def bracket(self):
        assert self.take('[')
        start = self.i
        depth = 1
        while depth:
            ch = self.text[self.i]
            self.i += 1
            depth += (ch == '[') - (ch == ']')
        return self.text[start:self.i-1].strip()

    def string(self):
        self.whitespace()
        out = []
        quoted = False
        while self.i < len(self.text):
            ch = self.text[self.i]
            if ch == "'":
                self.i += 1
                if self.text[self.i:self.i+1] == "'":
                    self.i += 1
                else:
                    quoted = not quoted
                    continue
            elif ch == '\\':
                self.i += 1
                esc = self.text[self.i]
                if esc in 'uU':
                    n = 4 if esc == 'u' else 8
                    ch = chr(int(self.text[self.i+1:self.i+1+n], 16))
                    self.i += n
                else:
                    ch = {'n': '\n', 'r': '\r', 't': '\t'}.get(esc, esc)
                self.i += 1
            elif not quoted and (ch in PATTERN_SPACE or ch in self.syntax):
                break
            else:
                self.i += 1
            out.append(ch)
        assert out and not quoted, (self.i, self.text[self.i:self.i+24])
        return ''.join(out)

    def starred(self):
        text = self.string()
        yield from text
        while self.take('-'):
            end = self.string()
            yield from map(chr, range(ord(text[-1]) + 1, ord(end[0])))
            yield from end
            text = end


class Node:
    __slots__ = ('base', 'value', 'prev', 'next')

    def __init__(self, base):
        self.base = base
        self.value = None
        self.prev = self.next = self


class Tailoring:
    def __init__(self, root):
        self.root = root
        self.mapping = {}
        self.gaps = {}
        self.reorder = ()
        self.upper = False
        self.case_level = False
        self.shifted = False
        self.backwards = False
        self.unihan = False
        self.tertiary_only = False
        self.suppress = set()
        self.contexts = {'\u00b7': ['L', 'l']}

    def insert(self, level, anchor, before):
        if isinstance(anchor, int):
            base = anchor - before
            key = level, base
            if key not in self.gaps:
                self.gaps[key] = Node(base)
            anchor = self.gaps[key]
        item = Node(anchor.base)
        if not before:
            left, right = anchor, anchor.next
        else:
            left, right = anchor.prev, anchor
        left.next = right.prev = item
        item.prev, item.next = left, right
        return item

    def apply(self, text, imports):
        r = RuleText(text)
        current = None
        before = None
        while op := r.peek():
            if op == '[':
                command = r.bracket()
                match command.split(maxsplit=1):
                    case ['import', target]:
                        if target == 'und-u-co-private-unihan':
                            self.unihan = True
                        self.apply(imports(target), imports)
                    case ['reorder', scripts]:
                        self.reorder = tuple(scripts.split())
                    case ['caseFirst', case]:
                        self.upper = case == 'upper'
                    case ['caseLevel', 'on']:
                        self.case_level = True
                    case ['alternate', 'shifted']:
                        self.shifted = True
                    case ['backwards', '2']:
                        self.backwards = True
                    case ['suppressContractions', pattern]:
                        self.suppress.update(parse_set(pattern))
                    case ['strength', '3']:
                        self.tertiary_only = True
                    case ['optimize', _] | ['normalization', 'on']:
                        pass
                    case _:
                        raise ValueError(command)
                continue
            if r.take('&'):
                position = r.bracket() if r.peek() == '[' else None
                before = None
                if position and position.startswith('before '):
                    before = int(position.split()[1]) - 1
                    position = r.bracket() if r.peek() == '[' else None
                if position is None:
                    current = self.root.lookup(self.root.ucd.nfd(r.string()), self.mapping, self.contexts)
                else:
                    current = (self.root.positions[position],)
                continue
            if r.take('='):
                level = None
            else:
                level = -1
                while r.take('<'):
                    level += 1
                assert 0 <= level <= 3, (r.i, text[r.i:r.i+30])
            if r.take('*'):
                operands = ((p, '', '') for p in r.starred())
            else:
                prefix = ''
                operand = r.string()
                if r.take('|'):
                    prefix, operand = operand, r.string()
                ext = r.string() if r.take('/') else ''
                operands = [(operand, prefix, ext)]
            for operand, prefix, ext in operands:
                operand, prefix, ext = map(self.root.ucd.nfd, (operand, prefix, ext))
                if level is not None:
                    active = (0, 1, 2, 4)[level]
                    cursor = next((i for i in range(len(current)-1, -1, -1)
                                   if any(current[i][j] for j in (0, 1, 2, 4)[:level+1])), -1)
                    if cursor == -1:
                        current = (ZERO,)
                        cursor = 0
                    ce = list(current[cursor])
                    bound = ce[active]
                    if active == 0 and isinstance(bound, int) and bound >= HAN_REF:
                        bound = implicit(bound - HAN_REF, self.root.unified)
                    if not bound and before is None:
                        # Completely ignorable CEs precede tertiary, secondary, or
                        # primary weights respectively.
                        if level == 1 and not ce[0]:
                            bound = self.root.positions['first primary ignorable'][1] - 1
                        elif level == 2 and not any(ce[:2]):
                            bound = 0x3c00
                    ce[active] = self.insert(active, bound, before is not None)
                    if before is not None:
                        assert before == level
                        before = None
                    for i in (0, 1, 2, 4)[level+1:]:
                        ce[i] = COMMON[i]
                    current = (*current[:cursor], tuple(ce))
                root_case = [ce[3] for ce in self.root.lookup(operand, {}, {'\u00b7': ['L', 'l']}) if ce[0]]
                primary_count = sum(bool(ce[0]) for ce in current)
                if primary_count and len(root_case) > primary_count:
                    last = set(root_case[primary_count-1:])
                    root_case[primary_count-1:] = [last.pop() if len(last) == 1 else 1]
                cases = iter(root_case)
                regular = tuple((p, s, t, next(cases, 0) if p else 2 if t and not s else 0, q)
                                for p, s, t, _, q in current)
                extension = self.root.lookup(ext, self.mapping, self.contexts)
                self.mapping[prefix, operand] = (*regular, *extension)
                if prefix:
                    prior = self.contexts.setdefault(operand, [])
                    if prefix not in prior:
                        prior.append(prefix)
                        prior.sort(key=len, reverse=True)

    def finish(self):
        for sentinel in self.gaps.values():
            n = sentinel.next
            i = 1
            while n is not sentinel:
                assert i < STEP
                n.value = n.base * STEP + i
                i += 1
                n = n.next

        def value(w):
            return w * STEP if isinstance(w, int) else w.value

        return {key: tuple((value(p), value(s), value(t), c, value(q)) for p, s, t, c, q in ces)
                for key, ces in self.mapping.items()}


def parse_set(pattern):
    assert pattern.startswith('[') and pattern.endswith(']'), pattern
    pattern = re.sub(r'\\u([a-fA-F0-9]{4})', lambda m: chr(int(m[1], 16)), pattern[1:-1])
    for match in re.finditer(r'([^\s-])(?:-([^\s-]))?', pattern):
        lo = ord(match[1])
        hi = ord(match[2]) if match[2] else lo
        yield from range(lo, hi + 1)


class Collations:
    def __init__(self, cldr, ucd):
        self.cldr = cldr
        self.root = Root(cldr.archive.read('common/uca/FractionalUCA.txt').decode(), ucd)
        self.data = {}
        self.defaults = {}
        types = [element for key, element in cldr.types('bcp47/collation.xml')
                 if key == 'co' and element.get('deprecated') != 'true']
        self.types = {element['name'] for element in types}
        self.aliases = {alias: element['name'] for element in types
                        for alias in element.get('alias', '').split()}
        for path in cldr.archive.namelist():
            if not path.startswith('common/collation/') or not path.endswith('.xml'):
                continue
            locale = Path(path).stem
            xml = cldr.xml(path.removeprefix('common/'))
            if default := xml.findtext('collations/defaultCollation'):
                self.defaults[locale] = default
            for co in xml.findall('collations/collation'):
                if co.get('alt') is None and (text := co.findtext('cr')):
                    self.data[locale, co.get('type')] = text
        self.parents = {}
        for group in cldr.supplemental.findall('parentLocales'):
            components = group.get('component', '').split()
            if not components or 'collations' in components:
                for item in group:
                    if item.get('localeRules') != 'nonlikelyScript':
                        self.parents.update(dict.fromkeys(item.get('locales').split(), item.get('parent')))
        # Regional requests can omit a script that has its own collation,
        # such as zh-TW and the traditional Chinese default.
        for locale in cldr.coverage:
            base = locale.split('_')[0]
            likely = cldr.likely.get(tag(locale))
            if likely and len(locale.split('_')) == 2 and len(locale.split('_')[1]) != 4:
                script = likely.split('-')[1]
                parent = f'{base}_{script}'
                if parent in self.defaults or any(l == parent for l, _ in self.data):
                    self.parents.setdefault(locale, parent)

    def ancestors(self, locale):
        while locale != 'root':
            yield locale
            locale = self.parents.get(locale, locale.rpartition('_')[0] or 'root')
        yield 'root'

    def import_rules(self, tag):
        locale, _, name = tag.partition('-u-co-')
        locale = 'root' if locale == 'und' else locale.replace('-', '_')
        name = name or 'standard'
        for parent in self.ancestors(locale):
            for kind in (name, *(k for k, v in self.aliases.items() if v == name)):
                if (parent, kind) in self.data:
                    return self.data[parent, kind]
        raise KeyError(tag)

    @cache
    def compile(self, key):
        compilation = Tailoring(self.root)
        if key is not None:
            try:
                compilation.apply(self.data[key], self.import_rules)
            except (ValueError, AssertionError, KeyError, IndexError) as exc:
                raise ValueError(key) from exc
        return compilation

    def generate(self):
        root = self.root
        pool = Blob()
        root_id = pool.add({k: tuple((p*STEP, s*STEP, t*STEP, c, 0) for p, s, t, c, _ in v)
                            for k, v in root.mapping.items()}, (), (), 0, root)
        assert root_id == 0
        compiled_ids = {None: 0}

        def id_for(key):
            if key not in compiled_ids:
                c = self.compile(key)
                data = {k: v for k, v in c.finish().items() if k[1] and (ord(k[1][0]) in c.suppress or
                        v != tuple((p*STEP, s*STEP, t*STEP, case, 0)
                                   for p, s, t, case, _ in root.mapping.get(k, ())))}
                flags = (c.upper | c.case_level << 1 | c.shifted << 2 | c.backwards << 3
                         | c.unihan << 4 | c.tertiary_only << 5)
                stroke = {}
                if key == ('zh', 'stroke'):
                    data, stroke = pack_stroke(data, root.radicals)
                compiled_ids[key] = pool.add(data, c.reorder, c.suppress, flags, root, stroke)
            return compiled_ids[key]

        locales = {}
        ids = {}
        supported = set()
        for requested, locale in sorted(self.cldr.exposed_locales(), key=lambda item: tag(item[0])):
            inherited = tuple(self.ancestors(locale))
            default = next((self.defaults[p] for p in inherited if p in self.defaults), 'standard')
            by_type = {}
            for parent in inherited:
                by_type.update({t: (l, t) for l, t in self.data if l == parent and t not in by_type})
            variants = tuple(sorted((name, id_for(key)) for t, key in by_type.items()
                                    if (name := self.aliases.get(t, t)) in self.types
                                    and name not in ('standard', 'search')))
            supported.update(t for t, _ in variants)
            pair = (id_for(by_type.get(default)), id_for(by_type.get('search')), variants)
            idx = ids.setdefault(pair, len(ids))
            locales[tag(requested)] = idx
        if self.cldr.exposed is None:
            for key, maximized in self.cldr.likely.items():
                if maximized.lower() in locales and key.count('-') == 1 and len(key.split('-')[1]) in (2, 3):
                    if key.split('-')[0] == maximized.split('-')[0] and key.split('-')[1] == maximized.lower().split('-')[2]:
                        locales.setdefault(key, locales[maximized.lower()])
        output = ['// Generated by tools/generate_collation.py.', '', 'use super::LocaleData;', '']
        output.append(rows('LOCALES', '(&str, u16)', (
            f'({literal(k)}, {i})' for k, i in sorted(locales.items()))))
        output.append(rows('LOCALE_DATA', 'LocaleData', (
            f'({standard}, {search}, &[' + ', '.join(f'({literal(t)}, {i})' for t, i in variants) + '])'
            for standard, search, variants in ids)))
        output.append(rows('UNIFIED', '(u32, u32)', (f'(0x{lo:x}, 0x{hi:x})' for lo, hi in sorted(root.unified))))
        output.append(rows('DIGITS', 'u32', (f'0x{cp:x}' for cp in root.digits)))
        ccc = []
        for cp, cls in sorted((ord(ch), c) for ch, c in root.ucd.classes.items()):
            if ccc and ccc[-1][1] + 1 == cp and ccc[-1][2] == cls:
                ccc[-1] = (ccc[-1][0], cp, cls)
            else:
                ccc.append((cp, cp, cls))
        output.append(rows('COMBINING_CLASSES', '(u32, u32, u8)', (
            f'(0x{lo:x}, 0x{hi:x}, {cls})' for lo, hi, cls in ccc)))
        output.append(rows('GROUPS', 'u32', (f'0x{p:x}' for p in root.group_bounds)))
        output.append('#[rustfmt::skip]\npub static SUPPORTED_COLLATIONS: &[&str] = &['
                      + ', '.join(map(literal, sorted(supported))) + '];\n')
        blob, common_s, common_t = pool.write(pack_pages(root.radicals))
        output.append(f'pub(super) const COMMON_S: u64 = {common_s};\n'
                      f'pub(super) const COMMON_T: u64 = {common_t};\n')
        return {'src/collation/tables.rs': '\n'.join(output).encode(), 'data/collation.bin': blob}


def pack_stroke(mapping, radicals):
    # Each CLDR stroke bucket is already in radical-stroke order. Keep its
    # number per unified ideograph and reuse the common radical order. Reserve
    # gaps for the punctuation and other characters interleaved by the rules.
    start = HAN_START * STEP
    boundaries = sorted(ces[0][0] for (_, text), ces in mapping.items()
                        if text.startswith('\ufdd0') and 0x2800 <= ord(text[1]) <= 0x28ff)
    by_weight = {}
    for (prefix, text), ces in mapping.items():
        if not prefix and len(text) == len(ces) == 1 and ord(text) in radicals:
            by_weight[ces[0][0]] = ord(text)
    weights = sorted({ce[0] for ces in mapping.values() for ce in ces if start < ce[0] < start + STEP})
    remapped = {}
    strokes = {}
    prev = start
    for weight in weights:
        bucket = bisect_right(boundaries, weight)
        base = start + (bucket << STROKE_SHIFT)
        cp = by_weight.get(weight)
        if cp is not None:
            new = base + ((radicals[cp] + 1) << 8)
            strokes[cp] = bucket
        else:
            new = max(base, prev) + 1
        assert prev < new < base + (1 << STROKE_SHIFT), (weight, cp, bucket)
        remapped[weight] = prev = new
    assert prev < 0x830000 * STEP and len(strokes) == len(radicals)
    mapped = {k: tuple((remapped.get(p, p), s, t, c, q) for p, s, t, c, q in ces)
              for k, ces in mapping.items()}
    return mapped, strokes


class Blob:
    def __init__(self):
        self.index = []
        self.parts = {}
        self.expansions = bytearray()
        self.expansion_tokens = {}
        self.sequences = bytearray()
        self.context_ids = {}
        self.contexts = bytearray()
        self.element_ids = {}
        self.elements = bytearray()
        self.primary = {}
        self.strength_ids = {}
        self.secondary = {0, COMMON[1] * STEP}
        self.tertiary = {0, COMMON[2] * STEP}
        self.table_ids = {}

    def element(self, ce):
        p, s, t, c, q = ce
        if (s, t, c, q) == (COMMON[1]*STEP, COMMON[2]*STEP, 0, 0):
            if p % STEP == 0 and 0 < p // STEP < 0x900000:
                return p // STEP
            delta = p - HAN_START*STEP
            if 0 < delta < STROKE_TOKEN - 0x900000:
                return 0x900000 + delta
        if ce not in self.element_ids:
            self.element_ids[ce] = 0xa00000 + len(self.elements) // 5
            weaker = (s, t, c, q)
            if weaker not in self.strength_ids:
                self.strength_ids[weaker] = len(self.strength_ids)
                self.secondary.add(s)
                self.tertiary.add(t)
            if p % STEP == 0 and p < 0xf00000 * STEP:
                token = p // STEP
            elif p >= HAN_REF * STEP and p % STEP == 0:
                token = 0xf00000 + (p // STEP - HAN_REF)
                assert token < 0xf40000
            else:
                token = 0xf40000 + self.primary.setdefault(p, len(self.primary))
            self.elements.extend(pack24(token) + struct.pack('<H', self.strength_ids[weaker]))
        return self.element_ids[ce]

    def expansion(self, ces):
        if not ces:
            return 0
        if len(ces) == 1:
            return self.element(ces[0])
        if ces not in self.parts:
            assert len(ces) <= 32
            self.parts[ces] = 0xc00000 + len(self.expansions)
            self.expansions.append(len(ces))
            for ce in ces:
                token = self.element(ce)
                token = self.expansion_tokens.setdefault(token, len(self.expansion_tokens))
                self.expansions.extend(struct.pack('<H', token))
        return self.parts[ces]

    def context(self, prefix, suffix):
        key = prefix, suffix
        if key not in self.context_ids:
            self.context_ids[key] = len(self.contexts)
            self.contexts.extend(bytes((len(prefix), len(suffix))))
            for ch in prefix + suffix:
                self.contexts.extend(pack24(ord(ch)))
        return self.context_ids[key]

    def add(self, mapping, reorder, suppress, flags, root, stroke=None):
        singles, contractions = {}, defaultdict(list)
        for (prefix, text), ces in mapping.items():
            if not text or text.startswith(('\ufdd0', '\ufdd1')):
                continue
            if not prefix and len(text) == 1:
                singles[ord(text)] = ces
            else:
                contractions[ord(text[0])].append((prefix, text[1:], ces))
        single_tokens = {}
        for cp, ces in singles.items():
            if stroke and cp in stroke:
                assert len(ces) == 1 and ces[0][1:] == (COMMON[1]*STEP, COMMON[2]*STEP, 0, 0)
                single_tokens[cp] = STROKE_TOKEN + stroke[cp]
            else:
                single_tokens[cp] = self.expansion(ces)
        pages = pack_pages(single_tokens)
        heads = bytearray()
        items = bytearray()
        for cp, contexts in sorted(contractions.items()):
            heads.extend(pack24(cp) + pack24(len(items)//6))
            contexts.sort(key=lambda x: (len(x[1]), len(x[0])), reverse=True)
            for pre, suffix, ces in contexts:
                items.extend(pack24(self.context(pre, suffix)) + pack24(self.expansion(ces)))
        heads.extend(pack24(0xffffff) + pack24(len(items)//6))

        order = list(root.group_bounds)
        named = [p for p in order if root.groups[p] in reorder and root.groups[p] != 'implicit']
        natural = [p for p in order if p not in named and not root.groups[p].startswith('fixed-')]
        # Unspecified special groups stay first. 'others' places all remaining
        # scripts and the implicit group at an explicit position.
        others = list(natural)
        rank = []
        for special in ('space', 'punctuation', 'symbol', 'currency', 'digit'):
            for p in natural:
                if root.groups[p] == special:
                    rank.append(p)
                    others.remove(p)
        for script in (*reorder, *(() if 'others' in reorder else ('others',))):
            if script == 'others':
                rank.extend(others)
            else:
                rank.extend(p for p in named if root.groups[p] == script)
        if len(rank) != len(order)-2:
            raise ValueError((reorder, rank))
        rank = bytes([0, *(rank.index(p)+1 for p in order[1:-1]), len(order)-1])
        if rank == bytes(range(len(order))):
            rank = b''
        suppressed = b''.join(map(pack24, sorted(suppress)))
        fields = (bytes(pages), bytes(heads), bytes(items), rank, suppressed)
        key = (flags, *fields)
        if key not in self.table_ids:
            header = struct.pack('<B6I', flags, *map(len, fields), len(self.sequences))
            self.sequences.extend(b''.join(fields))
            self.table_ids[key] = len(self.index)
            self.index.append(header)
        return self.table_ids[key]

    def write(self, radicals):
        def ranks(values):
            # Zero is ignorable. Reserve one for the merge separator.
            return {w: i + bool(i) for i, w in enumerate(sorted(values))}

        secondary = ranks(self.secondary)
        tertiary = ranks(self.tertiary)
        strengths = bytearray()
        for s, t, c, q in self.strength_ids:
            s, t = secondary[s], tertiary[t]
            assert s < (1 << 13) and t < (1 << 10) and c < 4 and q < 128
            strengths.extend(struct.pack('<I', s | t << 13 | c << 23 | q << 25))
        primary = b''.join(p.to_bytes(6, 'little') for p in self.primary)
        tokens = b''.join(map(pack24, self.expansion_tokens))
        blob = (struct.pack('<8I', len(self.index), len(self.elements), len(self.expansions),
                            len(self.contexts), len(strengths), len(radicals), len(primary), len(tokens))
                + b''.join(self.index) + self.elements + self.expansions + self.contexts
                + strengths + radicals + primary + tokens + self.sequences)
        return blob, secondary[COMMON[1] * STEP], tertiary[COMMON[2] * STEP]


def pack_pages(singles):
    """A sparse page directory, then interned pages of 64 code points."""
    pages = defaultdict(list)
    for cp, value in sorted(singles.items()):
        pages[cp >> 6].append((cp & 63, value))
    header = bytearray(struct.pack('<H', len(pages)))
    payload = bytearray()
    ids = {}
    for page, entries in pages.items():
        mask = sum(1 << i for i, _ in entries)
        values = [v for _, v in entries]
        base = min(values)
        step = 0 if len(values) == 1 else values[1] - values[0]
        if -128 <= step <= 127 and all(v == values[0] + i*step for i, v in enumerate(values)):
            body = b'\x00' + pack24(values[0]) + struct.pack('<b', step)
        else:
            width = (max(values) - base).bit_length()
            packed_len = (width * len(values) + 7) // 8
            if packed_len + 3 < 3 * len(values):
                packed = sum((v - base) << (i * width) for i, v in enumerate(values))
                body = bytes([width]) + pack24(base) + packed.to_bytes(packed_len, 'little')
            else:
                body = b'\x18' + b''.join(map(pack24, values))
        if mask == (1 << 64) - 1:
            record = bytes([body[0] | 0x80]) + body[1:]
        else:
            record = body[:1] + struct.pack('<Q', mask) + body[1:]
        if record not in ids:
            ids[record] = len(payload)
            payload.extend(record)
        header.extend(struct.pack('<H', page) + pack24(ids[record]))
    return header + payload


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('archive', type=Path)
    parser.add_argument('unicode_data', type=Path)
    parser.add_argument('--check', action='store_true')
    args = parser.parse_args()
    with args.archive.open('rb') as stream:
        digest = hashlib.file_digest(stream, 'sha256').hexdigest()
    if digest != SHA256:
        parser.error(f'CLDR {VERSION} SHA-256 mismatch: {digest}')
    ucd = args.unicode_data.read_bytes()
    if hashlib.sha256(ucd).hexdigest() != UCD_SHA256:
        parser.error('Unicode 18.0.0 UnicodeData.txt SHA-256 mismatch')
    with ZipFile(args.archive) as archive:
        content = Collations(Cldr(archive), UnicodeData(ucd.decode())).generate()
    root = Path(__file__).resolve().parent.parent
    for path, data in content.items():
        output = root / path
        if args.check:
            if output.read_bytes() != data:
                parser.error(f'{path} differs from the generated tables')
        else:
            output.parent.mkdir(parents=True, exist_ok=True)
            output.write_bytes(data)
        print(f'{path}: {len(data):,} bytes')


if __name__ == '__main__':
    main()
