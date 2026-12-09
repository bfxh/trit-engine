//! Stable IDs. No naked `u64` in public APIs when a semantic ID exists.

use std::fmt;

macro_rules! id_type {
    ($name:ident, $prefix:literal) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(pub u64);

        impl $name {
            pub const fn new(value: u64) -> Self {
                Self(value)
            }

            pub const fn get(self) -> u64 {
                self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}{}", $prefix, self.0)
            }
        }
    };
}

id_type!(FrameId, "frame:");
id_type!(ZoneId, "zone:");
id_type!(AuthorityId, "authority:");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_have_stable_display_prefixes() {
        assert_eq!(FrameId::new(7).to_string(), "frame:7");
        assert_eq!(ZoneId::new(9).to_string(), "zone:9");
        assert_eq!(AuthorityId::new(3).to_string(), "authority:3");
    }
}
