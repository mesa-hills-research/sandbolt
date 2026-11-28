#[derive(Clone, Copy)]
pub(super) struct LunarYear {
    pub(super) start: i64,
    pub(super) long: u16,
    pub(super) leap_month: u8,
}

impl LunarYear {
    pub(super) fn read(bytes: &[u8], first: i32, year: i32) -> Option<Self> {
        let row = usize::try_from(year.checked_sub(first)?)
            .ok()?
            .checked_mul(7)?;
        let &[a, b, c, d, e, f, g] = bytes.get(row..)?.first_chunk::<7>()?;
        let flags = u32::from_le_bytes([e, f, g, 0]);
        Some(Self {
            start: i64::from(i32::from_le_bytes([a, b, c, d])),
            long: flags as u16 & 0x1fff,
            leap_month: (flags >> 13) as u8,
        })
    }

    pub(super) fn months(self) -> u8 {
        12 + u8::from(self.leap_month != 0)
    }

    pub(super) fn month_start(self, month: u8) -> i64 {
        debug_assert!((1..=self.months() + 1).contains(&month));
        let count = i64::from(month - 1);
        let mask = (1_u16 << count) - 1;
        self.start + 29 * count + i64::from((self.long & mask).count_ones())
    }
}
