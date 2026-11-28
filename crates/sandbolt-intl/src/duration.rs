use crate::number::NumberLocale;
use crate::packed::{table, text};

const CLOCKS: &[u8] = include_bytes!("../data/duration_clocks.bin");

#[derive(Clone, Copy, Debug)]
pub struct Clock {
    pub hour_width: u8,
    pub hour_minute_separator: &'static str,
    pub minute_second_separator: &'static str,
}

impl Clock {
    pub fn new(locale: NumberLocale) -> Self {
        let (rows, pool) = table::<13>(CLOCKS);
        let name = locale.name();
        let i = rows
            .binary_search_by(|row| text(pool, &row[..4]).cmp(name))
            .unwrap();
        let row = &rows[i];
        Self {
            hour_width: row[12],
            hour_minute_separator: text(pool, &row[4..8]),
            minute_second_separator: text(pool, &row[8..12]),
        }
    }
}
