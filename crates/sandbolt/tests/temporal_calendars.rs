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
