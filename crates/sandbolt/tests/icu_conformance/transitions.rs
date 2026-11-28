// The fixture mappings come from Ekuma's ICU adapters (0BSD).
use std::fmt::Display;

use sandbolt::{JsEngine, Persistent};

use super::runner::{Group, Release, Suite, call, engine, function};
use super::source::{from, quoted, resource, table};

const PACIFIC: &str = "America/Los_Angeles";
const SECOND: i128 = 1_000_000_000;

pub(super) fn register(suite: &mut Suite) {
    suite.add(Release::Cldr49, "transitions/caltest.cpp", wall_times);
    suite.add(Release::Cldr49, "transitions/tzoffloc.cpp", offsets);
    suite.add(Release::Cldr49, "transitions/tztest.cpp", historical);
    suite.add(Release::Cldr49, "transitions/tzbdtest.cpp", boundaries);
    suite.add(
        Release::Cldr49,
        "transitions/TimeZoneBoundaryTest.java",
        java_transitions,
    );
}

struct Zones {
    js: JsEngine,
    utc: Persistent,
    wall: Persistent,
    instant: Persistent,
    count: Persistent,
}

impl Zones {
    fn new() -> Self {
        let mut js = engine();
        let utc = function(&mut js, "s => (Date.parse(s + 'Z') / 1000).toString()");
        let wall = function(
            &mut js,
            r#"(zone, wall, disambiguation) => {
            try {
                return (Temporal.ZonedDateTime.from(wall + '[' + zone + ']', {disambiguation}).epochMilliseconds / 1000).toString();
            } catch(e) { if(e instanceof RangeError) return e.name; throw e; }
        }"#,
        );
        let instant = function(
            &mut js,
            r#"(zone, epoch) => {
            const zoned = Temporal.Instant.fromEpochNanoseconds(BigInt(epoch)).toZonedDateTimeISO(zone);
            const local = zoned.toPlainDateTime().toZonedDateTime('UTC').epochNanoseconds;
            return [zoned.offsetNanoseconds / 1e9, local].join(' ');
        }"#,
        );
        let count = function(
            &mut js,
            r#"(zone,year) => {
            let zoned = Temporal.Instant.from(year + '-01-01T00:00:00Z').toZonedDateTimeISO(zone);
            const end = Temporal.Instant.from((+year + 1) + '-01-01T00:00:00Z').epochNanoseconds;
            for(let count=0;count<367;count++) {
                const next=zoned.getTimeZoneTransition('next');
                if(!next || next.epochNanoseconds >= end) return count;
                if(next.epochNanoseconds <= zoned.epochNanoseconds) throw Error('Transition does not advance');
                zoned=next;
            }
            throw Error('More than 366 transitions in one year');
        }"#,
        );
        Self {
            js,
            utc,
            wall,
            instant,
            count,
        }
    }

    fn unix(&mut self, iso: &str) -> i64 {
        call(&mut self.js, &self.utc, &[iso]).parse().unwrap()
    }

    fn point(&mut self, group: &mut Group, id: impl Display, zone: &str, time: i128, offset: i64) {
        let got = call(&mut self.js, &self.instant, &[zone, &time.to_string()]);
        group.compare(
            id,
            format!("{offset} {}", time + i128::from(offset) * SECOND),
            got,
        );
    }

    fn boundary(
        &mut self,
        group: &mut Group,
        line: usize,
        zone: &str,
        at: i64,
        before: i64,
        after: i64,
    ) {
        let at = i128::from(at) * SECOND;
        self.point(group, format_args!("{line}:before"), zone, at - 1, before);
        self.point(group, format_args!("{line}:after"), zone, at, after);
    }

    fn disambiguate(
        &mut self,
        group: &mut Group,
        line: usize,
        zone: &str,
        wall: &str,
        earlier: i64,
        later: i64,
        gap: bool,
    ) {
        for (mode, want) in [
            ("earlier", Some(earlier)),
            ("later", Some(later)),
            ("compatible", Some(if gap { later } else { earlier })),
            ("reject", (earlier == later).then_some(earlier)),
        ] {
            let want = want.map_or_else(|| "RangeError".to_owned(), |n| n.to_string());
            let got = call(&mut self.js, &self.wall, &[zone, wall, mode]);
            group.compare(format_args!("{line}:{mode}"), want, got);
        }
    }

    fn count(&mut self, group: &mut Group, line: usize, zone: &str, year: &str, expected: &str) {
        let got = call(&mut self.js, &self.count, &[zone, year]);
        group.compare(line, expected, got.as_str());
    }
}

fn fixture(group: &Group, name: &str) -> String {
    group.fixture(&format!("icu4c/source/test/intltest/{name}"))
}

fn csv(text: &str) -> Vec<&str> {
    text.trim()
        .trim_matches(['{', '}'])
        .split(',')
        .map(str::trim)
        .collect()
}
fn literal(s: &str) -> String {
    String::from_utf16(&quoted(s)[0]).unwrap()
}
fn number(s: &str) -> i64 {
    s.parse()
        .unwrap_or_else(|_| panic!("unexpected ICU time field {s:?}"))
}
fn month(s: &str) -> i64 {
    1 + [
        "JANUARY",
        "FEBRUARY",
        "MARCH",
        "APRIL",
        "MAY",
        "JUNE",
        "JULY",
        "AUGUST",
        "SEPTEMBER",
        "OCTOBER",
        "NOVEMBER",
        "DECEMBER",
    ]
    .iter()
    .position(|&m| {
        m == s
            .trim_start_matches("UCAL_")
            .trim_start_matches("Calendar::")
    })
    .unwrap() as i64
}
fn wall(y: i64, m: i64, d: i64, h: i64, min: i64, s: i64) -> String {
    format!("{y:04}-{m:02}-{d:02}T{h:02}:{min:02}:{s:02}")
}

fn wall_times(group: &mut Group) {
    let fixture = fixture(group, "caltest.cpp");
    let mut zones = Zones::new();
    for (table_name, skipped) in [("RPDATA[] =", false), ("SKDATA[] =", true)] {
        let mut previous = None;
        for (line, row) in table(&fixture, table_name) {
            if row.starts_with("{nullptr") {
                break;
            }
            let zone = literal(&row);
            let fields: Vec<_> = row
                .split("CalFields(")
                .skip(1)
                .map(|f| {
                    let c: Vec<_> = csv(f.split_once(')').unwrap().0)
                        .into_iter()
                        .map(number)
                        .collect();
                    wall(c[0], c[1], c[2], c[3], c[4], c[5])
                })
                .collect();
            assert_eq!(fields.len(), if skipped { 4 } else { 3 });
            let (w, earlier, later) = (
                zones.unix(&fields[0]),
                zones.unix(&fields[2]),
                zones.unix(&fields[1]),
            );
            zones.disambiguate(group, line, &zone, &fields[0], earlier, later, skipped);
            if earlier != later && previous == Some(w - 1) {
                let (a, b) = (w - earlier, w - later);
                let (before, after) = if skipped { (b, a) } else { (a, b) };
                zones.boundary(group, line, &zone, later, before, after);
            }
            if earlier == later {
                previous = Some(w);
            }
            if skipped {
                group.exclude("Temporal does not expose ICU's next valid wall-time policy");
            }
        }
    }
}

fn offsets(group: &mut Group) {
    let fixture = fixture(group, "tzoffloc.cpp");
    let (_, zone) = from(&fixture, "TESTZONES[0] =");
    let zone = literal(zone.lines().next().unwrap());
    let dates = table(&fixture, " DATES[NUM_DATES][6] =");
    let offsets = table(&fixture, " OFFSETS1[NUM_DATES] =");
    let standard = table(&fixture, " OFFSETS2[NUM_DATES][2] =");
    let daylight = table(&fixture, " OFFSETS3[][2] =");
    let one = offsets
        .iter()
        .flat_map(|(line, row)| csv(row).into_iter().map(|h| (*line, h)))
        .filter(|(_, s)| !s.is_empty())
        .collect::<Vec<_>>();
    assert_eq!(dates.len(), one.len());
    assert_eq!(dates.len(), standard.len());
    assert_eq!(dates.len(), daylight.len());
    let mut zones = Zones::new();
    let hour = |s: &str| number(s.trim().strip_suffix("*HOUR").unwrap_or(s)) * 3600;
    let mut previous = 0;
    let mut unique_before = false;
    for (i, (line, row)) in dates.into_iter().enumerate() {
        let [y, m, d, h, min, standard_wall]: [&str; 6] = csv(&row).try_into().unwrap();
        let wall = wall(number(y), month(m), number(d), number(h), number(min), 0);
        let time = zones.unix(&wall);
        let standard = csv(&standard[i].1);
        let daylight = csv(&daylight[i].1);
        let raw = hour(standard[0]);
        let std = raw + hour(standard[1]);
        let dst = hour(daylight[0]) + hour(daylight[1]);
        let local_standard = standard_wall.split_once('+').map_or_else(
            || hour(standard_wall),
            |(h, m)| hour(h) + number(m.trim().strip_suffix("*MINUTE").unwrap()) * 60,
        );
        let midnight = time - number(h) * 3600 - number(min) * 60;
        zones.point(
            group,
            format_args!("{}:{i}:standard", one[i].0),
            &zone,
            i128::from(midnight + local_standard - raw) * SECOND,
            hour(one[i].1),
        );
        let (earlier, later) = (time - std.max(dst), time - std.min(dst));
        let unique = earlier == later;
        zones.disambiguate(
            group,
            line,
            &zone,
            &wall,
            earlier,
            later,
            !unique && previous == std.min(dst),
        );
        if unique_before && !unique {
            zones.boundary(
                group,
                line,
                &zone,
                later,
                previous,
                if previous == std { dst } else { std },
            );
        }
        if unique {
            previous = std;
        }
        unique_before = unique;
        group.exclude("ICU custom SimpleTimeZone");
        group.exclude("ICU custom RuleBasedTimeZone");
    }
}

fn historical(group: &mut Group) {
    let fixture = fixture(group, "tztest.cpp");
    let (offset, section) = from(&fixture, "::TestHistorical()");
    let mut zones = Zones::new();
    for (line, row) in table(section, "} DATA[]") {
        let c = csv(&row);
        if c[0] == "nullptr" {
            break;
        }
        zones.point(
            group,
            offset + line,
            &literal(c[0]),
            i128::from(number(c[1])) * SECOND,
            3600 * number(c[2].strip_suffix("*H").unwrap()),
        );
    }
}

fn boundaries(group: &mut Group) {
    let fixture = fixture(group, "tzbdtest.cpp");
    let tzdata = group.fixture("icu4c/source/data/misc/zoneinfo64.txt");
    let mut zones = Zones::new();
    for (i, row) in fixture.lines().map(str::trim).enumerate() {
        let line = i + 1;
        if let Some(args) = row.strip_prefix("verifyMapping(*") {
            let args = csv(args.strip_suffix(");").unwrap());
            let zone = if args[0] == "utccal" { "UTC" } else { PACIFIC };
            let date = wall(
                number(args[1]),
                month(args[2]),
                number(args[3]),
                number(args[4]),
                0,
                0,
            );
            let epoch = number(args[5].strip_suffix(".0").unwrap()) * 3600;
            let utc = zones.unix(&date);
            zones.point(
                group,
                format_args!("{line}:instant"),
                zone,
                i128::from(epoch) * SECOND,
                utc - epoch,
            );
            let got = call(&mut zones.js, &zones.wall, &[zone, &date, "compatible"]);
            group.compare(format_args!("{line}:wall"), epoch.to_string(), got);
        }
        let candidate = if row.starts_with("const UDate TimeZoneBoundaryTest::PST_1997_") {
            Some((
                PACIFIC,
                row.split_once(" = ")
                    .unwrap()
                    .1
                    .strip_suffix(".0;")
                    .unwrap(),
            ))
        } else if row.starts_with("findDaylightBoundaryUsingTimeZone(date(97,")
            && row.ends_with(", z);")
        {
            Some((
                "Australia/Adelaide",
                row.split_once(".0, z);")
                    .unwrap()
                    .0
                    .rsplit_once(',')
                    .unwrap()
                    .1
                    .trim(),
            ))
        } else {
            None
        };
        if let Some((zone, ms)) = candidate {
            let at = number(ms) / 1000;
            let (_, data) = resource(&tzdata, &format!("/* {zone} */ :table {{"));
            let (_, trans) = resource(data, "trans:intvector {");
            let (_, values) = resource(data, "typeOffsets:intvector {");
            let (_, map) = resource(data, "typeMap:bin {");
            let pre = if data.contains("transPre32:intvector {") {
                csv(resource(data, "transPre32:intvector {").1).len() / 2
            } else {
                0
            };
            let index = csv(trans).iter().position(|s| number(s) == at).unwrap() + pre;
            let values = csv(values);
            let bytes = literal(map);
            let delta = |index: usize| {
                let i = usize::from(u8::from_str_radix(&bytes[index * 2..][..2], 16).unwrap()) * 2;
                number(values[i]) + number(values[i + 1])
            };
            zones.boundary(group, line, zone, at, delta(index - 1), delta(index));
        }
        if row.starts_with("testUsingBinarySearch(tz,") {
            group.exclude("ICU custom SimpleTimeZone");
        }
    }
    let (offset, method) = from(&fixture, "TimeZoneBoundaryTest::TestStepwise()");
    let mut zone = String::new();
    for (i, row) in method
        .lines()
        .map(str::trim)
        .take_while(|r| *r != "}")
        .enumerate()
    {
        if row.contains("TimeZone::createTimeZone(") {
            zone = literal(row);
        }
        if let Some(args) = row.strip_prefix("findBoundariesStepwise(") {
            let c = csv(args.strip_suffix(");").unwrap());
            let zone = if zone == "PST" { PACIFIC } else { &zone };
            zones.count(group, offset + i + 1, zone, c[0], c[3]);
        }
    }
}

fn java_transitions(group: &mut Group) {
    let data = group.fixture(
        "icu4j/main/core/src/test/java/com/ibm/icu/dev/test/timezone/TimeZoneBoundaryTest.java",
    );
    let (offset, method) = from(&data, "void TestStepwise()");
    let mut zones = Zones::new();
    for (i, row) in method
        .lines()
        .map(str::trim)
        .take_while(|r| *r != "}")
        .enumerate()
    {
        if row.contains("safeGetTimeZone(\"America/Phoenix\")") {
            let args = csv(row.split_once(");").unwrap().0);
            zones.count(group, offset + i + 1, "America/Phoenix", args[0], args[3]);
        }
    }
}
