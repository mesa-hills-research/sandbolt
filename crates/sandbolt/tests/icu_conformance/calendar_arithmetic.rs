// The fixture mappings come from Ekuma's ICU adapters (0BSD).
use sandbolt::{JsEngine, Persistent};

use super::runner::{Group, Release, Suite, call, engine, function};
use super::source::{from, quoted, resource, resource_entries, table};

const JAVA: &str = "icu4j/main/core/src/test/java/com/ibm/icu/dev/test/calendar/";
const CALENDARS: &str = "icu4c/source/data/misc/supplementalData.txt";

pub(super) fn register(suite: &mut Suite) {
    for (name, run) in [
        (
            "calendar-arithmetic/HebrewTest.java",
            hebrew as fn(&mut Group),
        ),
        ("calendar-arithmetic/DangiTest.java", dangi),
        ("calendar-arithmetic/CopticTest.java", |g| {
            alexandrian(g, "coptic", "CopticTest.java")
        }),
        ("calendar-arithmetic/EthiopicTest.java", |g| {
            alexandrian(g, "ethiopic", "EthiopicTest.java")
        }),
        ("calendar-arithmetic/IndianTest.java", indian),
        (
            "calendar-arithmetic/CalendarRegressionTest.java",
            gregorian_add,
        ),
        (
            "calendar-arithmetic/InTemporalLeapYearTest.java",
            gregorian_leap,
        ),
        (
            "calendar-arithmetic/TemporalMonthCodeTest.java",
            month_codes,
        ),
        ("calendar-arithmetic/OrdinalMonthTest.java", ordinal_months),
        ("calendar-arithmetic/incaltst.cpp", japanese),
        ("calendar-arithmetic/ccaltst.c", era_years),
        ("calendar-arithmetic/caltest.cpp", chinese),
        ("calendar-arithmetic/era-boundaries", era_boundaries),
    ] {
        suite.add(Release::Cldr49, name, run);
    }
}

fn number(s: &str) -> i32 {
    s.trim()
        .parse()
        .unwrap_or_else(|_| panic!("expected a calendar field, got {s:?}"))
}

fn text(units: &[u16]) -> String {
    String::from_utf16(units).unwrap()
}

fn month(s: &str) -> i32 {
    let code = s
        .trim_start_matches("Calendar.")
        .trim_start_matches("UCAL_");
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
    .position(|&m| m == code)
    .unwrap() as i32
}

fn code(month: i32, leap: bool) -> String {
    format!("M{month:02}{}", if leap { "L" } else { "" })
}

fn iso(year: i32, month: i32, day: i32) -> String {
    format!("{year:04}-{month:02}-{day:02}")
}

fn cols<const N: usize>(row: &str) -> [&str; N] {
    row.trim()
        .trim_matches(['{', '}'])
        .split(',')
        .map(str::trim)
        .collect::<Vec<_>>()
        .try_into()
        .unwrap_or_else(|_| panic!("expected {N} calendar columns in {row:?}"))
}

fn calendar_id(name: &str) -> &str {
    match name {
        "gregorian" => "gregory",
        "ethiopic-amete-alem" => "ethioaa",
        _ => name,
    }
}

fn java(group: &Group, name: &str) -> String {
    group.fixture(&format!("{JAVA}{name}"))
}

fn section(source: &str, method: &str, marker: &str) -> Vec<(usize, String)> {
    let (offset, body) = from(source, method);
    table(body, marker)
        .into_iter()
        .map(|(line, row)| (line + offset, row))
        .collect()
}

fn hebrew_code(index: i32) -> String {
    match index {
        5 => code(5, true),
        ..5 => code(index + 1, false),
        _ => code(index, false),
    }
}

fn hebrew_named(name: &str) -> String {
    let months = [
        "TISHRI", "HESHVAN", "KISLEV", "TEVET", "SHEVAT", "ADAR_1", "ADAR", "NISAN", "IYAR",
        "SIVAN", "TAMUZ", "AV", "ELUL",
    ];
    hebrew_code(months.iter().position(|&m| m == name).unwrap() as i32)
}

fn unit(name: &str) -> &'static str {
    match name.trim_start_matches("Calendar.") {
        "MONTH" => "months",
        "DATE" => "days",
        "YEAR" => "years",
        _ => panic!("unexpected ICU add field {name}"),
    }
}

struct DateAdd {
    js: JsEngine,
    add: Persistent,
}

impl DateAdd {
    fn new() -> Self {
        let mut js = engine();
        let add = function(
            &mut js,
            r#"(calendar, year, monthCode, day, unit, amount) => {
            try {
                const d = Temporal.PlainDate.from({calendar, year: +year, monthCode, day: +day}, {overflow:'reject'}).add({[unit]: +amount});
                return [d.year,d.monthCode,d.day].join(' ');
            } catch (e) { if (e instanceof RangeError) return e.name; throw e; }
        }"#,
        );
        Self { js, add }
    }

    fn check(
        &mut self,
        group: &mut Group,
        line: usize,
        calendar: &str,
        input: [&str; 3],
        output: [&str; 3],
        delta: [&str; 2],
    ) {
        let got = call(
            &mut self.js,
            &self.add,
            &[
                calendar,
                input[0],
                input[1],
                input[2],
                unit(delta[0]),
                delta[1],
            ],
        );
        group.compare(line, output.join(" "), got);
    }
}

fn hebrew(group: &mut Group) {
    let fixture = java(group, "HebrewTest.java");
    let mut add = DateAdd::new();
    for (line, row) in section(&fixture, "void TestAdd()", "new int[][] {") {
        let [y, m, d, u, n, wy, wm, wd] = cols(&row);
        add.check(
            group,
            line,
            "hebrew",
            [y, &hebrew_named(m), d],
            [wy, &hebrew_named(wm), wd],
            [u, n],
        );
    }
    for (line, row) in section(&fixture, "void TestMonthMovement()", "int[] DATA =") {
        let [m, y, n, wm, wy, _, _] = cols(&row);
        add.check(
            group,
            line,
            "hebrew",
            [y, &hebrew_code(number(m) - 1), "1"],
            [wy, &hebrew_code(number(wm) - 1), "1"],
            ["MONTH", n],
        );
        group.exclude("ICU lenient field setting balances out-of-range months");
    }
    for _ in section(&fixture, "void TestRoll()", "new int[][] {") {
        group.exclude("Temporal has no field roll operation");
    }
}

fn dangi(group: &mut Group) {
    let fixture = java(group, "DangiTest.java");
    let mut add = DateAdd::new();
    for (line, row) in section(&fixture, "void TestAdd()", "new int[][] {") {
        let [y, m, l, d, u, n, wy, wm, wl, wd] = cols(&row);
        add.check(
            group,
            line,
            "dangi",
            [y, &code(number(m), l == "1"), d],
            [wy, &code(number(wm), wl == "1"), wd],
            [u, n],
        );
    }
    for _ in section(&fixture, "void TestRoll()", "new int[][] {") {
        group.exclude("Temporal has no field roll operation");
    }
}

fn alexandrian(group: &mut Group, calendar: &str, name: &str) {
    let fixture = java(group, name);
    let mut add = DateAdd::new();
    for (line, row) in table(&fixture, "final TestAddSetItem[] tests =") {
        let row = row
            .strip_prefix("new TestAddSetItem(")
            .unwrap()
            .strip_suffix(')')
            .unwrap();
        let [y, m, d, u, n, wy, wm, wd] = cols(row);
        add.check(
            group,
            line,
            calendar,
            [y, &code(number(m) + 1, false), d],
            [wy, &code(number(wm) + 1, false), wd],
            [u, n],
        );
    }
    let mut before = None;
    let mut after = None;
    let earlier_year = if calendar == "coptic" { "1" } else { "5500" };
    for (line, row) in section(&fixture, "void TestCases()", "final TestCase[] tests =") {
        let Some(row) = row.strip_prefix("new TestCase(") else {
            continue;
        };
        let fields: Vec<_> = row.split(',').map(str::trim).take(5).collect();
        let [jd, era, year, mon, day] = fields.as_slice() else {
            continue;
        };
        let jd = number(jd.strip_suffix(".5").unwrap());
        if (*era, *year, *mon, *day) == ("0", earlier_year, "13", "5") {
            let want = if calendar == "coptic" {
                "am 0 M13 5"
            } else {
                "aa 5500 M13 5"
            };
            before = Some((line, jd, want));
        }
        if (*era, *year, *mon, *day) == ("1", "1", "1", "1") {
            after = Some((line, jd, "am 1 M01 1"));
        }
    }
    let (before, after) = (before.unwrap(), after.unwrap());
    assert_eq!(after.1, before.1 + 1);
    let mut js = engine();
    let cross = function(
        &mut js,
        r#"(calendar,jd,step) => {
        const iso = Temporal.PlainDate.from('1970-01-01').add({days: +jd - 2440587});
        const d = iso.withCalendar(calendar).add({days:+step});
        return [d.era,d.eraYear,d.monthCode,d.day].join(' ');
    }"#,
    );
    for (orig, target, step) in [(before, after, "1"), (after, before, "-1")] {
        let got = call(&mut js, &cross, &[calendar, &orig.1.to_string(), step]);
        group.compare(target.0, target.2, got.as_str());
    }
}

fn indian(group: &mut Group) {
    let fixture = java(group, "IndianTest.java");
    let (offset, body) = from(&fixture, "void TestYearEdge()");
    let mut js = engine();
    let add = function(
        &mut js,
        "iso => Temporal.PlainDate.from(iso).withCalendar('indian').add({months:1}).withCalendar('iso8601').toString()",
    );
    let dates: Vec<_> = body
        .lines()
        .take_while(|row| !row.trim().starts_with("@Test"))
        .enumerate()
        .filter(|(_, row)| {
            row.trim()
                .starts_with("if (!fmt.format(cal.getTime()).equals(")
        })
        .map(|(i, row)| (offset + i + 1, text(&quoted(row)[0])))
        .collect();
    for pair in dates.windows(2) {
        let got = call(&mut js, &add, &[&pair[0].1]);
        group.compare(pair[1].0, &pair[1].1, &got);
    }
}

fn gregorian_add(group: &mut Group) {
    let fixture = java(group, "CalendarRegressionTest.java");
    let (offset, body) = from(&fixture, "void TestT8057()");
    let (_, set) = from(body, "cal.set(");
    let [year, mon, day] = cols(
        set.lines()
            .next()
            .unwrap()
            .strip_prefix("cal.set(")
            .unwrap()
            .strip_suffix(");")
            .unwrap(),
    );
    let (line, expected) = from(body, "long expected = ");
    let expected = expected
        .lines()
        .next()
        .unwrap()
        .strip_prefix("long expected = ")
        .unwrap()
        .split_once("L;")
        .unwrap()
        .0;
    let mut js = engine();
    let add = function(
        &mut js,
        "(year, month, day) => Temporal.ZonedDateTime.from({calendar:'gregory',year:+year,month:+month,day:+day,timeZone:'America/Los_Angeles'}).add({years:1}).epochMilliseconds.toString()",
    );
    let got = call(&mut js, &add, &[year, &month(mon).to_string(), day]);
    group.compare(offset + line + 1, expected, got.as_str());
}

fn gregorian_leap(group: &mut Group) {
    let fixture = java(group, "InTemporalLeapYearTest.java");
    let (offset, block) = from(&fixture, "void TestGregorian()");
    let (line, loop_source) = from(block, "for (int year = ");
    let loop_head = loop_source
        .lines()
        .next()
        .unwrap()
        .strip_prefix("for (int year = ")
        .unwrap();
    let (start, end) = loop_head.split_once("; year < ").unwrap();
    let end = end.split_once("; ++year)").unwrap().0;
    let mut js = engine();
    let leap = function(
        &mut js,
        "iso => Temporal.PlainDate.from(iso).withCalendar('gregory').inLeapYear",
    );
    for year in number(start)..number(end) {
        let expected = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
        let got = call(&mut js, &leap, &[&iso(year, 3, 7)]);
        group.compare(
            format_args!("{}:{year}", offset + line + 1),
            expected.to_string(),
            got,
        );
    }
    group.exclude("Other leap-year loops require an ICU calendar to compute expected results");
}

fn chinese(group: &mut Group) {
    let fixture = group.fixture("icu4c/source/test/intltest/caltest.cpp");
    let mut js = engine();
    let convert = function(
        &mut js,
        "iso => {const d=Temporal.PlainDate.from(iso).withCalendar('chinese'); return [d.monthCode,d.day].join(' ')}",
    );
    for (line, row) in section(
        &fixture,
        "void CalendarTest::TestChineseCalendarMonthInSpecialYear()",
        "} cases[] =",
    ) {
        let [y, m, d, cm, cd, leap] = cols(&row);
        let got = call(&mut js, &convert, &[&iso(number(y), month(m), number(d))]);
        let code = code(number(cm.strip_suffix("-1").unwrap()), leap == "true");
        group.compare(line, format!("{code} {cd}"), got);
    }
}

fn month_codes(group: &mut Group) {
    let fixture = java(group, "TemporalMonthCodeTest.java");
    let mut js = engine();
    let convert = function(
        &mut js,
        r#"(op, calendar, y, m, d) => {
        let date;
        if(op === 'fromIso') date = Temporal.PlainDate.from(y).withCalendar(calendar);
        else {
            const month = m.startsWith('M') ? {monthCode:m} : {month:+m};
            date = Temporal.PlainDate.from({calendar,year:+y,...month,day:+d},{overflow:'reject'});
        }
        if(op === 'toIso') return date.withCalendar('iso8601').toString();
        return [date.year,date.monthCode,date.day,date.month].join(' ');
    }"#,
    );
    for (line, row) in section(
        &fixture,
        "void TestGregorianCalendarSetTemporalMonthCode()",
        "Object[][] cases =",
    ) {
        let [y, m, d, c, ordinal] = cols(&row);
        let c = text(&quoted(c)[0]);
        let expected = format!("{y} {c} {d} {}", number(ordinal) + 1);
        for (mode, mon) in [("code", c), ("month", month(m).to_string())] {
            let got = call(&mut js, &convert, &[mode, "gregory", y, &mon, d]);
            group.compare(format_args!("{line}:{mode}"), &expected, &got);
        }
    }
    for (name, calendar) in [
        ("Chinese", "chinese"),
        ("Hebrew", "hebrew"),
        ("Coptic", "coptic"),
        ("Ethiopic", "ethiopic"),
    ] {
        let marker = format!("void Test{name}CalendarSetTemporalMonthCode()");
        for (line, row) in section(&fixture, &marker, "Object[][] cases =") {
            let values: Vec<_> = row
                .trim()
                .trim_matches(['{', '}'])
                .split(',')
                .map(str::trim)
                .collect();
            assert_eq!(values.len(), if calendar == "chinese" { 9 } else { 8 });
            let [y, m, d, cy, _, cd, c, ..] = values.as_slice() else {
                unreachable!()
            };
            let key = text(&quoted(c)[0]);
            let iso = iso(number(y), month(m), number(d));
            let expected = format!("{cy} {key} {cd} {}", number(values.last().unwrap()) + 1);
            let got = call(&mut js, &convert, &["fromIso", calendar, &iso, "", ""]);
            group.compare(format_args!("{line}:fromIso"), expected, got);
            let got = call(&mut js, &convert, &["toIso", calendar, cy, &key, cd]);
            group.compare(format_args!("{line}:toIso"), iso, got);
        }
    }
}

fn ordinary_year(calendar: &str, year: i32) -> i32 {
    match calendar {
        "buddhist" => year + 543,
        "roc" => year - 1911,
        _ => year,
    }
}

fn ordinal_months(group: &mut Group) {
    let fixture = java(group, "OrdinalMonthTest.java");
    let mut js = engine();
    let probe = function(
        &mut js,
        r#"(calendar,y,d,m,limit) => {
        try {
            const month = m.startsWith('M') ? {monthCode:m} : {month:+m};
            const result = Temporal.PlainDate.from({calendar,year:+y,day:+d,...month},{overflow:'reject'});
            return limit ? result.monthsInYear.toString() : [result.year,result.monthCode,result.day,result.month].join(' ');
        } catch(e) { if(e instanceof RangeError) return e.name; throw e; }
    }"#,
    );
    let mut run = |group: &mut Group, name: &str, method: &str, variables: &[(&str, i32)]| {
        let (offset, body) = from(&fixture, method);
        let mut year = 0;
        let mut day = "";
        for (i, row) in body.lines().enumerate().skip(1) {
            let line = offset + i + 1;
            let row = row.trim();
            if row == "@Test" || row.starts_with("private void ") {
                break;
            }
            if let Some(y) = row
                .strip_prefix("cc1.set(Calendar.EXTENDED_YEAR, ")
                .and_then(|s| s.strip_suffix(");"))
            {
                year = variables
                    .iter()
                    .find(|&&(key, _)| key == y)
                    .map_or_else(|| ordinary_year(name, number(y)), |(_, v)| *v);
            }
            if let Some(d) = row
                .strip_prefix("cc1.set(Calendar.DATE, ")
                .and_then(|s| s.strip_suffix(");"))
            {
                day = d;
            }
            if let Some((_, verify)) = row
                .split_once(", cc1, ")
                .filter(|_| row.starts_with("VerifyMonth("))
            {
                let [_, ordinal, _, code] = cols(verify.strip_suffix(");").unwrap());
                let code = code.trim_matches('"');
                let ordinal = (number(ordinal) + 1).to_string();
                let expected = format!("{year} {code} {day} {ordinal}");
                for (kind, value) in [("code", code), ("ordinal", ordinal.as_str())] {
                    let got = call(&mut js, &probe, &[name, &year.to_string(), day, value, ""]);
                    group.compare(format_args!("{line}:{name}:{kind}"), &expected, &got);
                }
            }
        }
        for (line, row) in section(&fixture, method, "String[] invalidMonthCodes =") {
            for v in quoted(&row) {
                let value = text(&v);
                let got = call(&mut js, &probe, &[name, &year.to_string(), day, &value, ""]);
                group.compare(
                    format_args!("{line}:{name}:{value}"),
                    "RangeError",
                    got.as_str(),
                );
            }
        }
        if method.contains("TestMostCalendarsSet") {
            let want = if matches!(name, "coptic" | "ethiopic" | "ethioaa") {
                format!("{year} M13 {day} 13")
            } else {
                "RangeError".into()
            };
            let got = call(&mut js, &probe, &[name, &year.to_string(), day, "M13", ""]);
            group.compare(format_args!("{offset}:{name}:M13"), want, got);
        }
    };
    for (_, row) in section(&fixture, "void TestLimits()", "Object[][] cases =") {
        group.exclude("Calendar-wide field limits have no Temporal property");
        let id = text(&quoted(&row)[0]);
        match id.as_str() {
            "chinese" | "dangi" | "hebrew" => {}
            "islamic" | "islamic-rgsa" => {
                group.exclude("Observational Islamic calendars have no Temporal equivalent")
            }
            id => run(group, calendar_id(id), "void TestMostCalendarsSet()", &[]),
        }
    }
    for (method, calendar) in [
        ("void TestChineseCalendarSet()", "chinese"),
        ("void TestDangiCalendarSet()", "dangi"),
    ] {
        let (_, body) = from(&fixture, method);
        let (_, args) = from(body, "RunTestChineseCalendarSet(");
        let args = args
            .lines()
            .next()
            .unwrap()
            .strip_prefix("RunTestChineseCalendarSet(")
            .unwrap()
            .strip_suffix(");")
            .unwrap();
        let [_, ordinary, leap] = cols(args);
        run(
            group,
            calendar,
            "void RunTestChineseCalendarSet(",
            &[
                ("notLeapYear", number(ordinary)),
                ("leapMarchYear", number(leap)),
            ],
        );
    }
    let (_, hebrew) = from(&fixture, "void TestHebrewCalendarSet()");
    let variable = |name: &str| {
        let (_, s) = from(hebrew, &format!("int {name} = "));
        number(
            s.lines()
                .next()
                .unwrap()
                .split_once('=')
                .unwrap()
                .1
                .trim_end_matches(';'),
        )
    };
    run(
        group,
        "hebrew",
        "void TestHebrewCalendarSet()",
        &[
            ("leapYear", variable("leapYear")),
            ("notLeapYear", variable("notLeapYear")),
        ],
    );
    for (line, row) in section(&fixture, "void TestActaulLimits()", "Object[][] cases =") {
        let [id, year, min, max] = cols(&row);
        let id = calendar_id(id.trim_matches('"'));
        if matches!(id, "islamic" | "islamic-rgsa") {
            group.exclude("Observational Islamic calendars have no Temporal equivalent");
            continue;
        }
        let year = ordinary_year(id, year.split('+').map(number).sum());
        let got = call(&mut js, &probe, &[id, &year.to_string(), "1", "M01", "yes"]);
        group.compare(line, (number(max) - number(min) + 1).to_string(), got);
    }
}

fn japanese(group: &mut Group) {
    let fixture = group.fixture("icu4c/source/test/intltest/incaltst.cpp");
    let mut js = engine();
    let era_check = function(
        &mut js,
        r#"(iso,era,year,month,day) => {
        const got = Temporal.PlainDate.from(iso).withCalendar('japanese');
        const reverse = Temporal.PlainDate.from({calendar:'japanese',era,eraYear:+year,month:+month,day:+day},{overflow:'reject'}).withCalendar('iso8601');
        return [got.era,got.eraYear,reverse.toString()].join(' ');
    }"#,
    );
    for (line, row) in section(
        &fixture,
        "void IntlCalendarTest::TestJapanese()",
        "int32_t data[] =",
    ) {
        if row.starts_with("-1,") {
            break;
        }
        let [era, year, sy, sm, sd] = cols(&row);
        let tag = era
            .strip_prefix("JapaneseCalendar_")
            .unwrap()
            .to_ascii_lowercase();
        let m = month(sm);
        let date = iso(number(sy), m, number(sd));
        let (name, ey) = if number(sy) < 1873 {
            ("ce", sy)
        } else {
            (tag.as_str(), year)
        };
        let got = call(&mut js, &era_check, &[&date, name, ey, &m.to_string(), sd]);
        group.compare(line, format!("{name} {ey} {date}"), got);
    }
}

fn era_years(group: &mut Group) {
    let fixture = group.fixture("icu4c/source/test/cintltst/ccaltst.c");
    let mut js = engine();
    let add = function(
        &mut js,
        r#"(calendar,era,eraYear) => {
        const d=Temporal.PlainDate.from({calendar,era,eraYear:+eraYear,month:1,day:1},{overflow:'reject'}).add({years:1});
        return [d.era,d.eraYear].join(' ');
    }"#,
    );
    for (line, row) in table(&fixture, "EraTestItem eraTestItems[]") {
        if row.contains("NULL") {
            continue;
        }
        let [tag, reverse] = cols(&row);
        let (_, cal) = tag.trim_matches('"').split_once("@calendar=").unwrap();
        let cal = calendar_id(cal);
        let eras: &[&str] = match cal {
            "gregory" => &["bce", "ce"],
            "roc" => &["broc", "roc"],
            "coptic" => &["am", "am"],
            "ethiopic" => &["aa", "am"],
            "buddhist" => &["be"],
            "hebrew" => &["am"],
            "indian" => &["shaka"],
            "persian" => &["ap"],
            "ethioaa" => &["aa"],
            "chinese" | "japanese" | "islamic" => {
                group.exclude("ICU era fields have no matching Temporal assertion for this row");
                continue;
            }
            _ => panic!("unexpected calendar {cal}"),
        };
        for (i, era) in eras.iter().enumerate() {
            let (mut from, mut to) = (2, 3);
            if i == 0 && reverse == "true" {
                to = 1;
                if cal == "coptic" {
                    from = 1 - from;
                    to = 1 - to;
                }
            }
            let got = call(&mut js, &add, &[cal, era, &from.to_string()]);
            group.compare(format_args!("{line}:{i}"), format!("{era} {to}"), got);
        }
    }
}

fn era_boundaries(group: &mut Group) {
    let fixture = group.fixture(CALENDARS);
    let (line, calendars) = resource(&fixture, "calendarData{");
    let calendars = resource_entries(calendars, line);
    let mut js = engine();
    let step = function(
        &mut js,
        r#"(calendar,iso,days) => {
        const d=Temporal.PlainDate.from(iso).withCalendar(calendar).add({days:+days});
        return [d.withCalendar('iso8601').toString(),d.era,d.eraYear].join(' ');
    }"#,
    );
    let previous = function(
        &mut js,
        "iso => Temporal.PlainDate.from(iso).subtract({days:1}).toString()",
    );
    let mut check = |group: &mut Group, name, line, date: &str, before, by, after, ay| {
        let prev = call(&mut js, &previous, &[date]);
        let forward = call(&mut js, &step, &[name, &prev, "1"]);
        let backward = call(&mut js, &step, &[name, date, "-1"]);
        group.compare(
            format_args!("{line}:{name}:next"),
            format!("{date} {after} {ay}"),
            forward,
        );
        group.compare(
            format_args!("{line}:{name}:previous"),
            format!("{prev} {before} {by}"),
            backward,
        );
    };
    let start = |name, id: &str| {
        let (cl, _, body) = *calendars.iter().find(|&&(_, key, _)| key == name).unwrap();
        let (el, eras) = resource(body, "eras{");
        let (l, _, block) = resource_entries(eras, cl + el - 1)
            .into_iter()
            .find(|&(_, key, _)| key == id)
            .unwrap();
        let (_, start) = resource(block, "start:intvector{");
        let [y, m, d] = cols(start.trim().trim_end_matches(','));
        (l, number(y), iso(number(y), number(m), number(d)))
    };
    for (name, id, before, after) in [
        ("gregorian", "1", "bce", "ce"),
        ("roc", "1", "broc", "roc"),
        ("islamic-civil", "0", "bh", "ah"),
        ("islamic-tbla", "0", "bh", "ah"),
        ("islamic-umalqura", "0", "bh", "ah"),
    ] {
        let (line, _, date) = start(name, id);
        check(group, calendar_id(name), line, &date, before, 1, after, 1);
    }
    let (line, _, ce) = start("gregorian", "1");
    check(group, "japanese", line, &ce, "bce", 1, "ce", 1);
    let mut prior = "ce";
    let mut prior_start = 1;
    for (i, era) in ["meiji", "taisho", "showa", "heisei", "reiwa"]
        .into_iter()
        .enumerate()
    {
        let (line, year, date) = start("japanese", &(232 + i).to_string());
        if era == "meiji" {
            check(group, "japanese", line, &date, "ce", year, "ce", year);
            check(
                group,
                "japanese",
                line + 1,
                "1873-01-01",
                "ce",
                1872,
                "meiji",
                1873 - year + 1,
            );
        } else {
            let last_year = year - i32::from(date.ends_with("-01-01"));
            check(
                group,
                "japanese",
                line,
                &date,
                prior,
                last_year - prior_start + 1,
                era,
                1,
            );
        }
        prior = era;
        prior_start = year;
    }
}
