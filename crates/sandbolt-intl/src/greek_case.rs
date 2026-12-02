//! Greek uppercase letter data from ICU4C.

pub const UPPER_MASK: u32 = 0x03ff;
pub const VOWEL: u32 = 0x1000;
pub const IOTA_SUBSCRIPT: u32 = 0x2000;
pub const ACCENT: u32 = 0x4000;
pub const DIAERESIS: u32 = 0x8000;

pub fn letter(cp: u32) -> u32 {
    let index = match cp {
        0x0370..=0x03ff => cp - 0x0370,
        0x1f00..=0x1fff => cp - 0x1f00 + 0x90,
        0x2126 => return 0x03a9 | VOWEL,
        _ => return 0,
    } as usize;
    let words = include_bytes!("../data/greek-upper.bin").as_chunks::<2>().0;
    u32::from(u16::from_le_bytes(words[index]))
}
