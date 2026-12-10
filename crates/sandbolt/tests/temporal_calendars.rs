#![cfg(feature = "intl-calendars")]

use sandbolt::Engine;

// Chinese and Dangi years outside 1900–2102 come from mean new moons and solar terms. Year -1
// ends in a leap month, M12L, and year 0 starts after it. The expected values are V8's.
#[test]
fn a_computed_year_that_ends_in_a_leap_month_meets_the_next() {
    for calendar in ["chinese", "dangi"] {
        let source = format!(
            r#"
            const calendar = "{calendar}";
            const show = (d) => [d.toString(), d.month, d.monthCode, d.daysInMonth, d.monthsInYear].join(" ");
            const run = (f) => {{ try {{ return f(); }} catch (e) {{ return e.name; }} }};
            const {{ PlainDate, PlainMonthDay, PlainYearMonth }} = Temporal;
            const date = (year, month, day) => PlainDate.from({{ calendar, year, month, day }});
            [
              run(() => show(PlainYearMonth.from({{ calendar, year: -1.0, month: 9223372036854775807 }}))),
              run(() => show(PlainYearMonth.from({{ calendar, year: -1, month: 14 }}, {{ overflow: "reject" }}))),
              run(() => show(PlainYearMonth.from({{ calendar, year: -1, month: 13 }}).add({{ months: 1 }}))),
              run(() => show(date(0, 1, 1))),
              run(() => show(date(-1, 12, 30).add({{ months: 1 }}))),
              run(() => show(date(-1, 13, 29).add({{ years: 1 }}))),
              run(() => date(-1, 13, 1).until(date(1, 1, 1), {{ largestUnit: "years" }}).toString()),
              run(() => date(0, 1, 1).since(date(-1, 13, 1), {{ largestUnit: "years" }}).toString()),
              run(() => PlainMonthDay.from({{ calendar, year: -1, month: 13, day: 29 }}).toString()),
            ].join("\n")
            "#
        );
        let expected = [
            "0000-01-23[u-ca=CAL] 13 M12L 29 13",
            "RangeError",
            "0000-02-21[u-ca=CAL] 1 M01 30 12",
            "0000-02-21[u-ca=CAL] 1 M01 30 12",
            "0000-02-20[u-ca=CAL] 13 M12L 29 13",
            "0001-02-08[u-ca=CAL] 12 M12 30 12",
            "P1Y1M",
            "P1M",
            "1972-02-13[u-ca=CAL]",
        ]
        .join("\n")
        .replace("CAL", calendar);
        let mut engine = Engine::new().unwrap();
        assert_eq!(
            engine.eval_to_string(&source).unwrap(),
            expected,
            "{calendar}"
        );
    }
}

// Persian years follow the 33-year rule, except that ICU4C lists 78 years from 1502 to 2987
// whose leap day belongs to the year after. The expected values are V8's.
#[test]
fn persian_leap_days_follow_the_corrected_rule() {
    let source = r#"
        const { PlainDate } = Temporal;
        const rows = [1501, 1502, 1503, 1504, 2986, 2987, 2988, 2989].map((year) => {
          const d = PlainDate.from({ calendar: "persian", year, month: 1, day: 1 });
          return [year, d.withCalendar("iso8601"), d.daysInYear, d.inLeapYear].join(" ");
        });
        for (const iso of ["2124-03-19", "2124-03-20", "3609-03-20", "3610-03-20", "3610-03-21"]) {
          const d = PlainDate.from(iso).withCalendar("persian");
          rows.push([iso, d.year, d.month, d.day].join(" "));
        }
        try {
          PlainDate.from({ calendar: "persian", year: 1502, month: 12, day: 30 }, { overflow: "reject" });
        } catch (e) {
          rows.push(e.name);
        }
        rows.join("\n")
    "#;
    let expected = [
        "1501 2122-03-21 365 false",
        "1502 2123-03-21 365 false",
        "1503 2124-03-20 366 true",
        "1504 2125-03-21 365 false",
        "2986 3607-03-21 365 false",
        "2987 3608-03-20 365 false",
        "2988 3609-03-20 366 true",
        "2989 3610-03-21 365 false",
        "2124-03-19 1502 12 29",
        "2124-03-20 1503 1 1",
        "3609-03-20 2988 1 1",
        "3610-03-20 2988 12 30",
        "3610-03-21 2989 1 1",
        "RangeError",
    ];
    let mut engine = Engine::new().unwrap();
    assert_eq!(engine.eval_to_string(source).unwrap(), expected.join("\n"));
}
