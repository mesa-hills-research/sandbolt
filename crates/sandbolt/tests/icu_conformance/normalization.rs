// The fixture mapping comes from Ekuma's ICU adapter (0BSD).
use std::collections::HashSet;

use super::runner::{Group, Release, Suite, call, engine, function};

const CURRENT: &str = "icu4c/source/data/unidata/NormalizationTest.txt";
const HISTORIC: &str = "icu4c/source/test/testdata/NormalizationTest-3.2.0.txt";

pub(super) fn register(suite: &mut Suite) {
    suite.add(Release::Unicode17, "NormalizationTest.txt", |group| {
        run(group, CURRENT, HashSet::new());
    });
    suite.add(Release::Unicode17, "NormalizationTest-3.2.0.txt", |group| {
        let current = group.fixture(CURRENT);
        run(
            group,
            HISTORIC,
            rows(&current).map(|(_, row)| row).collect(),
        );
    });
}

fn rows(text: &str) -> impl Iterator<Item = (usize, [String; 5])> + '_ {
    text.lines().enumerate().filter_map(|(i, row)| {
        let row = row.split('#').next().unwrap().trim();
        if row.is_empty() || row.starts_with("@Part") {
            return None;
        }
        let columns: Vec<String> = row
            .trim_end_matches(';')
            .split(';')
            .map(|column| {
                column
                    .split_ascii_whitespace()
                    .map(|cp| char::from_u32(u32::from_str_radix(cp, 16).unwrap()).unwrap())
                    .collect()
            })
            .collect();
        let columns = columns
            .try_into()
            .unwrap_or_else(|_| panic!("normalization fixture line {} needs five columns", i + 1));
        Some((i + 1, columns))
    })
}

fn run(group: &mut Group, path: &str, mut seen: HashSet<[String; 5]>) {
    let mut engine = engine();
    let normalize = function(&mut engine, "(text, form) => text.normalize(form)");
    let fixture = group.fixture(path);
    for (line, row) in rows(&fixture) {
        if path == HISTORIC && !seen.insert(row.clone()) {
            group.exclude("Normalization row already tested");
            continue;
        }
        let mut want = Vec::new();
        let mut got = Vec::new();
        for (form, columns) in [
            ("NFC", [1, 1, 1, 3, 3]),
            ("NFD", [2, 2, 2, 4, 4]),
            ("NFKC", [3; 5]),
            ("NFKD", [4; 5]),
        ] {
            for (input, expected) in row.iter().zip(columns) {
                want.push(row[expected].clone());
                got.push(call(&mut engine, &normalize, &[input, form]));
            }
        }
        group.compare(line, want, got);
    }
}
