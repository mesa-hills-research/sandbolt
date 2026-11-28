// The date resource mappings follow Ekuma's 0BSD adapters.

use super::source::resource;
use crate::runner::{Group, call, engine, function};

pub(super) fn formats(group: &mut Group) {
    let data = group.fixture("icu4c/source/test/testdata/format.txt");
    let data = resource(&data);
    let mut vm = engine();
    let fun = function(
        &mut vm,
        r#"(locale, calendar, zone, spec, date) => {
        const opts = {calendar, timeZone: zone};
        const pattern = spec.startsWith("PATTERN=");
        if (pattern) {
            opts.era = "short";
            opts.year = spec === "PATTERN=G yy" ? "2-digit" : "numeric";
        } else {
            for (const setting of spec.split(",")) {
                const [key, style] = setting.split("=");
                opts[key.toLowerCase() + "Style"] = style.replace("RELATIVE_", "").toLowerCase();
            }
        }
        let ms;
        if (date.startsWith("MILLIS=")) {
            ms = Number(date.slice(7));
        } else {
            const relative = date.startsWith("RELATIVE_ADD:");
            const fields = Object.fromEntries((relative ? date.slice(13) : date).split(",").map(s => s.split("=")));
            const months = ["JANUARY", "FEBRUARY", "MARCH", "APRIL", "MAY", "JUNE", "JULY", "AUGUST",
                            "SEPTEMBER", "OCTOBER", "NOVEMBER", "DECEMBER"];
            const m = fields.MONTH ?? "0";
            const month = Number.isNaN(+m) ? months.indexOf(m) + 1 : +m + 1;
            const monthCode = "M" + String(month).padStart(2, "0") + (fields.IS_LEAP_MONTH === "1" ? "L" : "");
            const bag = {calendar, timeZone: zone, monthCode, day: relative ? 1 : +(fields.DATE ?? 1),
                         hour: +(fields.HOUR_OF_DAY ?? 0), minute: +(fields.MINUTE ?? 0), second: +(fields.SECOND ?? 0)};
            if (fields.ERA !== undefined) {
                bag.era = (calendar === "roc" ? ["broc", "roc"] : ["bce", "ce"])[+fields.ERA];
                bag.eraYear = +fields.YEAR;
            } else {
                bag.year = relative ? 2000 : +(fields.EXTENDED_YEAR ?? fields.YEAR);
            }
            ms = Temporal.ZonedDateTime.from(bag).epochMilliseconds;
        }
        const fmt = new Intl.DateTimeFormat(locale, opts);
        if (!pattern) return fmt.format(ms);
        const parts = fmt.formatToParts(ms);
        return ["era", "year"].map(type => parts.find(p => p.type === type).value).join(" ");
    }"#,
    );
    for section in &data.child("TestData").children {
        if !section
            .child("Settings")
            .children
            .iter()
            .any(|row| row.child("Type").values == ["date_format"])
        {
            continue;
        }
        assert_eq!(
            section.child("Headers").values,
            ["locale", "zone", "spec", "date", "str"]
        );
        for row in &section.child("Cases").children {
            let [locale, zone, spec, date, want] = row.values[..] else {
                panic!("invalid date case at {}", row.line)
            };
            if (spec.starts_with("PATTERN=") && !matches!(spec, "PATTERN=G y" | "PATTERN=G yy"))
                || spec.contains("RELATIVE_")
                    && (date.starts_with("RELATIVE_") || spec.contains(','))
            {
                continue;
            }
            let (locale, calendar) = locale
                .split_once("@calendar=")
                .unwrap_or((locale, "gregory"));
            let calendar = if calendar == "gregorian" {
                "gregory"
            } else {
                calendar
            };
            let zone = if zone.is_empty() {
                "America/Los_Angeles"
            } else {
                zone
            };
            let actual = call(
                &mut vm,
                &fun,
                &[&locale.replace('_', "-"), calendar, zone, spec, date],
            );
            group.compare(row.line, want, &actual);
        }
    }
}
