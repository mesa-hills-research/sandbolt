//! Operands for class decoration instructions.

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Kind {
    Method,
    Getter,
    Setter,
    Field,
    Accessor,
    Class,
}

impl Kind {
    pub const fn from_flags(flags: u8) -> Option<Self> {
        Some(match flags & 7 {
            0 => Self::Method,
            1 => Self::Getter,
            2 => Self::Setter,
            3 => Self::Field,
            4 => Self::Accessor,
            5 => Self::Class,
            _ => return None,
        })
    }
}

pub const STATIC: u8 = 8;
pub const PRIVATE: u8 = 16;

pub const MAKE_METADATA: u8 = 3;
pub const PUBLISH_METADATA: u8 = 4;
pub const INITIALIZE_EXTRAS: u8 = 6;
pub const TRANSFORM_VALUE: u8 = 7;
pub const METHOD_PREPARED: u8 = 8;
