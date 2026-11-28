# sandbolt-intl

Parses and resolves locale identifiers and supplies CLDR data for Sandbolt. Applications enable the `intl` feature on `sandbolt` rather than depending on this crate directly.

## Regenerating the data

Download [`cldr-common-49.zip`](https://www.unicode.org/Public/cldr/49/cldr-common-49.zip) and pass it to `python3 -I tools/generate.py`. The generator checks the pinned SHA-256 before reading the archive. Add `--check` to compare the output with the checked-in tables. The tables use the Unicode License v3 in `LICENSE-UNICODE`.

List formatting uses the modern coverage locales and their CLDR children. The locale identifier tables also cover tags without formatter data.

Generate the `Intl.Segmenter` tables with `python3 -I tools/generate_segmenter.py UCD.zip cldr-common-49.zip`. Use the [Unicode 17.0.0 archive](https://www.unicode.org/Public/17.0.0/ucd/UCD.zip). The generator checks both archives and packs the Unicode boundary tests alongside the property data. Use `--check` to compare the output with the checked-in files.

Segmentation follows the default Unicode grapheme, word and sentence rules. Word breaks do not use dictionaries for Thai, Lao or other scripts that require them.

Generate the `Intl.DisplayNames` tables with `python3 -I tools/generate_display_names.py cldr-common-49.zip`. Use `--check` to compare the output with the checked-in files. The tables store local names and follow CLDR parent locales for inherited names.
