# sandbolt-intl

Parses and resolves locale identifiers and supplies CLDR data for Sandbolt. Applications enable the `intl` feature on `sandbolt` rather than depending on this crate directly.

## Regenerating the data

Download [`cldr-common-49.zip`](https://www.unicode.org/Public/cldr/49/cldr-common-49.zip) and pass it to `python3 -I tools/generate.py`. The generator checks the pinned SHA-256 before reading the archive. Add `--check` to compare the output with the checked-in tables. The tables use the Unicode License v3 in `LICENSE-UNICODE`.

List formatting uses the modern coverage locales and their CLDR children. The locale identifier tables also cover tags without formatter data.
