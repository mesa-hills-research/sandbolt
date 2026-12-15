# sandbolt-intl

Parses and resolves locale identifiers and supplies CLDR data for Sandbolt. In applications, depend on `sandbolt` rather than this crate. Use the default build or select the `intl-*` features you need.

## ICU conformance

From the workspace root, fetch ICU 78.3 and 79.1 and run the opt-in tests:

```sh
crates/sandbolt-intl/tools/fetch-icu.sh
cargo test -p sandbolt --test icu_conformance -- --ignored --nocapture
```

The fetch script caches ICU in `$XDG_CACHE_HOME/sandbolt/icu` or `~/.cache/sandbolt/icu`. To use another external cache, pass its path to the script and set `SANDBOLT_ICU_CACHE` to the same path for the test.

On Unix, set `TZDIR` to a nonexistent directory to use Sandbolt's bundled time-zone rules for the transition cases.

Use `SANDBOLT_ICU_FILTER` to select groups by name and `SANDBOLT_ICU_REPORT` to save all unexpected results to a file. The check fails if it finds an unlisted difference or if an entry in [the expected differences list](../sandbolt/tests/icu_conformance/expected-differences.tsv) no longer matches.

The fixture selection and adapter mappings draw on [Ekuma's 0BSD ICU adapters](https://github.com/hajimehoshi/ekuma/tree/v0.2.0/internal/icutest).

## Regenerating the data

Download [`cldr-common-49.zip`](https://www.unicode.org/Public/cldr/49/cldr-common-49.zip) and pass it to `python3 -I tools/generate.py`. The generator checks the pinned SHA-256 before reading the archive. Add `--check` to compare the output with the checked-in tables. The tables use the Unicode License v3 in `LICENSE-UNICODE`.

The following commands also accept `--check`:

| Data | Command |
|---|---|
| Numbers and plurals | `python3 -I tools/generate_numbers.py <archive>` |
| Relative time patterns | `python3 -I tools/generate_relative_time.py <archive>` |
| Duration clock patterns | `python3 -I tools/generate_duration.py <archive>` |

List, number, and date formatting use the modern coverage locales and their CLDR children. The locale identifier tables also cover tags without formatter data.

To generate the `Intl.Segmenter` tables, download the [Unicode 17.0.0 archive](https://www.unicode.org/Public/17.0.0/ucd/UCD.zip) and run `python3 -I tools/generate_segmenter.py UCD.zip cldr-common-49.zip`. The generator checks both archives and packs the Unicode boundary tests alongside the property data. Add `--check` to compare the output with the checked-in files.

Segmentation follows Unicode grapheme, word, and sentence rules. Greek uses CLDR sentence breaks at both forms of its question mark. For word segmentation the engine uses the text's script to select a dictionary for Chinese, Japanese, Thai, Khmer, or Burmese.

Run `python3 -I tools/generate_word_dictionaries.py <ICU-79.1-checkout>` to pack the word dictionaries from the checkout made by `tools/fetch-icu.sh`. The generator verifies the SHA-256 of each input. Use `--check` to compare the dictionaries and `LICENSE-ICU-DICTIONARIES` with the checked-in files. Cargo uses the packed data when `intl-segmenter` is enabled.

Run `python3 -I tools/generate_greek_case.py <ICU-79.1-checkout>` to regenerate the Greek uppercase letter data from the same checkout. It accepts `--check`.

Run `python3 -I tools/generate_display_names.py cldr-common-49.zip` to generate the `Intl.DisplayNames` tables. These include the currency names shared with `Intl.NumberFormat`. The tables store local names and use CLDR parent locales to look up inherited names.

Run `python3 -I tools/generate_datetime.py cldr-common-49.zip` for date patterns, names, and time-zone locations. `--check` compares them with `data/datetime.bin` and `data/zone-locations.bin`.

Pass a checkout of [ICU4X 2.4.0](https://github.com/unicode-org/icu4x/tree/031d9e89f6a3fd26a14491e090729d46094328fd) to `python3 -I tools/generate_calendars.py`. The generator checks the SHA-256 of each input. Add `--check` to compare the output with the checked-in calendar tables. Building the crate requires no extra tools or network access. The calendar data uses the Unicode License v3 in `LICENSE-ICU4X`.

Umm al-Qura uses the KACST month starts supplied by ICU4C for 1300–1600 AH (2,107 bytes). Outside those years it uses the civil Hijri calendar.

The Persian calendar uses the 33-year leap rule. For 78 years between 1502 and 2987 AP, the leap day moves to the following year. ICU4C 79.1 lists those years in `icu4c/source/i18n/persncal.cpp`.

Chinese and Dangi use the ICU4X lunisolar tables for 1900–2102 (1,421 bytes each). The tables follow Qing rules through 1911 and modern Chinese and Korean rules from 1912. Outside this range Sandbolt approximates the calendars using mean solar terms and new moons. The calculations use the recorded dates at both ends of the tables as reference points.

### Locale subsets

The checked-in tables cover all supported locales. To make a smaller build, run the locale data generator from `crates/sandbolt-intl` before building:

```sh
python3 -I tools/generate_locale_data.py cldr-common-49.zip UnicodeData.txt \
    --manifest tools/example-locales.json
```

The manifest is a JSON array of supported locale tags such as `fr-CA` and `zh-TW`. The generator always keeps `en-US`.

Formatters use inherited data and collation imports without exposing the source locales through `supportedLocalesOf`. Locale matching still strips subtags, so keeping `fr` also supports a request for `fr-CA`. To expose both `zh-TW` and `zh-Hant-TW`, list both tags.

The manifest changes locale-specific tables. Canonicalization, time-zone rules, calendars, and Unicode segmentation data stay available. Cargo still controls which services are built. Run the generator without `--manifest` to restore all locale data, or add `--check` to compare an existing set of tables with the generated output.

### Collation

Pass the CLDR archive and Unicode 18.0.0 [`UnicodeData.txt`](https://www.unicode.org/Public/18.0.0/ucd/UnicodeData.txt) to `python3 -IB tools/generate_collation.py`. The separate generator pins both inputs and supports `--check`. It compiles FractionalUCA, locale overlays, and canonical combining classes. The runtime derives ordinary implicit weights and Hangul decomposition. The radical-stroke table is shared by the Unihan collations.

Extract both `common/uca/CollationTest_CLDR_*_SHORT.txt` files from the CLDR archive and set `CLDR_UCA_TESTS` to their directory. Run `cargo test -p sandbolt-intl --features intl-collator cldr_root_order -- --ignored` to check both root orders.
