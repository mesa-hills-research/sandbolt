// The fixture mappings come from Ekuma's ICU adapters (0BSD).
use std::collections::{BTreeMap, BTreeSet};

use super::runner::{Group, Release, Suite, call, engine, function};
use super::source::{from, quoted, resource, resource_entries, table};

const KEY_TYPES: &str = "icu4c/source/data/misc/keyTypeData.txt";
const COLLATIONS: &str = "icu4c/source/data/coll";

pub(super) fn register(suite: &mut Suite) {
    for (name, run) in [
        ("locale-info/keyTypeData.txt", calendars as fn(&mut Group)),
        ("locale-info/coll/root.txt", collations),
        ("locale-info/curr/en.txt", currencies),
        ("locale-info/unit/en.txt", units),
        ("locale-info/timezoneTypes.txt", zones),
        ("locale-info/udatpg_test.c", hour_cycles_c),
        ("locale-info/DateTimeGeneratorTest.java", hour_cycles_java),
        ("locale-info/ULocaleTest.java", direction),
    ] {
        suite.add(Release::Cldr49, name, run);
    }
}

fn value(body: &str) -> String {
    String::from_utf16(&quoted(body)[0]).unwrap()
}

fn support(group: &mut Group, line: usize, key: &str, names: impl IntoIterator<Item = String>) {
    let names: BTreeSet<_> = names.into_iter().collect();
    let mut js = engine();
    let support = function(&mut js, "key => Intl.supportedValuesOf(key).join(' ')");
    group.compare(
        line,
        names.into_iter().collect::<Vec<_>>().join(" "),
        call(&mut js, &support, &[key]),
    );
}

fn calendars(group: &mut Group) {
    let data = group.fixture(KEY_TYPES);
    let (line, types) = resource(&data, "typeMap{");
    let (offset, cal) = resource(types, "calendar{");
    let mut available = Vec::new();
    for (_, name, body) in resource_entries(cal, line + offset) {
        if matches!(name, "islamic" | "islamic-rgsa") {
            group.exclude("Observational Islamic calendars have no Temporal equivalent");
            continue;
        }
        let alias = value(body);
        available.push(if alias.is_empty() { name.into() } else { alias });
    }
    support(group, line + offset + 1, "calendar", available);
}

fn collations(group: &mut Group) {
    let data = group.fixture(KEY_TYPES);
    let (line, types) = resource(&data, "typeMap{");
    let (offset, co) = resource(types, "collation{");
    let aliases: BTreeMap<_, _> = resource_entries(co, line + offset)
        .into_iter()
        .map(|(_, name, body)| (name, value(body)))
        .collect();
    let mut all = BTreeSet::new();
    let mut locales = BTreeMap::<String, BTreeSet<String>>::new();
    let paths = group.fixtures(COLLATIONS, ".txt");
    let mut root_line = 0;
    for path in paths {
        let data = group.fixture(&path);
        let Some(_) = data.find("collations{") else {
            continue;
        };
        let (offset, fixture) = resource(&data, "collations{");
        let locale = path
            .rsplit('/')
            .next()
            .unwrap()
            .strip_suffix(".txt")
            .unwrap();
        if locale == "root" {
            root_line = offset + 1;
        }
        let current = locales.entry(locale.to_owned()).or_default();
        for (_, name, _) in resource_entries(fixture, offset) {
            if matches!(name, "default" | "standard" | "search") || name.starts_with("private-") {
                group.exclude("Reserved or private ICU collation tailoring");
                continue;
            }
            let id = aliases
                .get(name)
                .filter(|s| !s.is_empty())
                .map_or(name, String::as_str);
            current.insert(id.to_owned());
            all.insert(id.to_owned());
        }
    }
    support(group, root_line, "collation", all);
    let mut js = engine();
    let lookup = function(
        &mut js,
        "tag => new Intl.Locale(tag).getCollations().join(' ')",
    );
    for tag in ["und", "de-DE-1996", "zh-Hant-TW", "ko-KR", "es-MX"] {
        let language = tag.split('-').next().unwrap();
        let mut expected = locales["root"].clone();
        if let Some(names) = locales.get(language) {
            expected.extend(names.iter().cloned());
        }
        let got = call(&mut js, &lookup, &[tag]);
        group.compare(
            format_args!("{root_line}:{tag}"),
            expected.into_iter().collect::<Vec<_>>().join(" "),
            got,
        );
    }
    group.compare(
        format_args!("{root_line}:zh-u-co-phonebk"),
        "phonebk".to_owned(),
        call(&mut js, &lookup, &["zh-u-co-phonebk"]),
    );
}

fn currencies(group: &mut Group) {
    let data = group.fixture("icu4c/source/data/curr/en.txt");
    let (line, body) = resource(&data, "Currencies{");
    support(
        group,
        line + 1,
        "currency",
        resource_entries(body, line)
            .into_iter()
            .map(|(_, name, _)| name.to_owned()),
    );
}

fn units(group: &mut Group) {
    // ECMA-402 permits only these simple units in NumberFormat.
    let allowed = "acre bit byte celsius centimeter day degree fahrenheit fluid-ounce foot gallon gigabit gigabyte gram hectare hour inch kilobit kilobyte kilogram kilometer liter megabit megabyte meter microsecond mile mile-scandinavian milliliter millimeter millisecond minute month nanosecond ounce percent petabyte pound second stone terabit terabyte week yard year";
    let allowed: BTreeSet<_> = allowed.split_ascii_whitespace().collect();
    let data = group.fixture("icu4c/source/data/unit/en.txt");
    let (line, body) = resource(&data, "units{");
    let mut names = Vec::new();
    for (section, _, body) in resource_entries(body, line) {
        for (_, name, _) in resource_entries(body, section - 1) {
            if allowed.contains(name) {
                names.push(name.to_owned());
            } else {
                group.exclude("ICU unit or pattern outside ECMA-402's sanctioned single units");
            }
        }
    }
    support(group, line + 1, "unit", names);
}

fn zones(group: &mut Group) {
    let data = group.fixture("icu4c/source/data/misc/timezoneTypes.txt");
    let (base, typemap) = resource(&data, "typeMap{");
    let (line, types) = resource(typemap, "timezone{");
    let (_, iana) = resource(resource(&data, "ianaMap{").1, "timezone{");
    let iana: BTreeMap<_, _> = resource_entries(iana, 0)
        .into_iter()
        .map(|(_, key, body)| (key, value(body)))
        .collect();
    let zoneinfo = group.fixture("icu4c/source/data/misc/zoneinfo64.txt");
    let names = quoted(resource(&zoneinfo, "Names {").1);
    let regions = quoted(resource(&zoneinfo, "Regions:array {").1);
    assert_eq!(names.len(), regions.len());
    let region_of: BTreeMap<_, _> = names
        .into_iter()
        .zip(regions)
        .map(|(n, r)| {
            (
                String::from_utf16(&n).unwrap(),
                String::from_utf16(&r).unwrap(),
            )
        })
        .collect();
    let mut global = BTreeSet::new();
    let mut local = BTreeMap::<&str, BTreeSet<String>>::new();
    for (_, name, _) in resource_entries(types, base + line) {
        let id = iana
            .get(name)
            .cloned()
            .unwrap_or_else(|| name.replace(':', "/"));
        let id = match id.as_str() {
            "Etc/Unknown" => {
                group.exclude("ICU unknown-zone sentinel");
                continue;
            }
            "Etc/UTC" | "Etc/GMT" => "UTC".to_owned(),
            _ => id,
        };
        let region = &region_of[&id];
        if region != "001" {
            local.entry(region).or_default().insert(id.clone());
        }
        global.insert(id);
    }
    support(group, base + line + 1, "timeZone", global);
    let mut js = engine();
    let zone_list = function(
        &mut js,
        "tag => { const v=new Intl.Locale(tag).getTimeZones(); return v===undefined ? 'undefined' : v.join(' '); }",
    );
    for (region, names) in &local {
        let tag = format!("und-{region}");
        let got = call(&mut js, &zone_list, &[&tag]);
        group.compare(
            &tag,
            names.iter().cloned().collect::<Vec<_>>().join(" "),
            got,
        );
    }
    let india = local["IN"].iter().cloned().collect::<Vec<_>>().join(" ");
    for (tag, want) in [
        ("en-IN-u-rg-uszzzz", india.as_str()),
        ("en-001", ""),
        ("en-u-rg-uszzzz", "undefined"),
    ] {
        let got = call(&mut js, &zone_list, &[tag]);
        group.compare(tag, want, got.as_str());
    }
}

fn hour_cycles_c(group: &mut Group) {
    let data = group.fixture("icu4c/source/test/cintltst/udatpg_test.c");
    let mut js = engine();
    let preferred = function(&mut js, "tag => new Intl.Locale(tag).getHourCycles()[0]");
    for (line, row) in table(&data, "HourCycleData testData[]") {
        let locale = value(&row).replace('_', "-");
        let (_, n) = row.split_once("UDAT_HOUR_CYCLE_").unwrap();
        let want = format!("h{}", n.trim_end_matches('}').trim());
        group.compare(line, want, call(&mut js, &preferred, &[&locale]));
    }
}

fn hour_cycles_java(group: &mut Group) {
    let data = group.fixture(
        "icu4j/main/core/src/test/java/com/ibm/icu/dev/test/format/DateTimeGeneratorTest.java",
    );
    let (offset, method) = from(&data, "void testRegionOverride()");
    let mut js = engine();
    let preferred = function(
        &mut js,
        "(tag,all) => {const arr=new Intl.Locale(tag).getHourCycles();return all ? arr.join(' ') : arr[0];}",
    );
    for (line, row) in table(method, "String[][] testCases") {
        let [tag, _, want]: [Vec<u16>; 3] = quoted(&row).try_into().unwrap();
        let tag = String::from_utf16(&tag).unwrap();
        let want = String::from_utf16(&want).unwrap();
        let want = format!("h{}", want.strip_prefix("HOUR_CYCLE_").unwrap());
        let (tag, kw) = tag.split_once('@').unwrap_or((&tag, ""));
        let mut tag = tag.replace('_', "-");
        let mut all = "";
        if let Some(value) = kw.strip_prefix("rg=") {
            tag.push_str(&format!("-u-rg-{}", value.to_ascii_lowercase()));
        }
        if let Some(value) = kw.strip_prefix("hours=") {
            tag.push_str(&format!("-u-hc-{value}"));
            all = "all";
        }
        group.compare(offset + line, want, call(&mut js, &preferred, &[&tag, all]));
    }
}

fn direction(group: &mut Group) {
    let data = group.fixture(
        "icu4j/main/common_tests/src/test/java/com/ibm/icu/dev/test/util/ULocaleTest.java",
    );
    let (offset, body) = from(&data, "void TestIsRightToLeft()");
    let mut js = engine();
    let rtl = function(
        &mut js,
        "tag => String(new Intl.Locale(tag).getTextInfo().direction)",
    );
    for (i, row) in body
        .lines()
        .enumerate()
        .skip(1)
        .map(|(i, row)| (i, row.trim()))
        .take_while(|(_, row)| *row != "}")
    {
        let tag = if row.contains("ULocale.ROOT.") {
            "und".to_owned()
        } else if row.contains("ULocale.CHINESE.") {
            "zh".to_owned()
        } else {
            value(row.split_once("new ULocale(").unwrap().1)
        };
        let want = if row.starts_with("assertTrue(") {
            "rtl"
        } else if tag == "he-Zyxw" {
            "undefined"
        } else {
            "ltr"
        };
        group.compare(offset + i + 1, want, call(&mut js, &rtl, &[&tag]).as_str());
    }
}
