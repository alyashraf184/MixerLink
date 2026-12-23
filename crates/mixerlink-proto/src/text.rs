//! Bounded text and list types. They cannot hold unsafe or oversized data, and
//! decoding fails (rather than truncating) when a peer sends some.

use crate::ProtoError;
use core::fmt;
use serde::de::{self, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::ops::Deref;
use unicode_normalization::{UnicodeNormalization, is_nfc};

/// Characters that can hide or reorder text on screen (spoofing tricks) or break logs.
#[must_use]
pub fn is_forbidden_char(c: char) -> bool {
    c.is_control()
        || matches!(c,
            '\u{061C}' | '\u{200B}'..='\u{200F}' | '\u{2028}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}' | '\u{FEFF}' | '\u{FFF9}'..='\u{FFFB}'
            | '\u{E0000}'..='\u{E007F}')
}

/// Text of at most `N` characters: NFC-normalised, trimmed, without control or
/// direction-override characters.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Text<const N: usize>(String);

impl<const N: usize> Text<N> {
    /// Cleans local input: strips forbidden characters, normalises, trims, truncates.
    #[must_use]
    pub fn clean(input: &str) -> Self {
        // Bound the work first: NFC never needs more than this many source chars.
        let stripped: String = input
            .chars()
            .take(N.saturating_mul(8).saturating_add(64))
            .filter(|c| !is_forbidden_char(*c))
            .nfc()
            .collect();
        let cut: String = stripped.trim().chars().take(N).collect();
        // Cutting can expose a trailing space or a composable tail; settle it.
        let settled: String = cut.trim().nfc().collect();
        if settled.chars().count() <= N {
            Self(settled)
        } else {
            Self(String::new())
        }
    }

    /// Accepts remote input only if it is already clean.
    pub fn strict(input: &str) -> Result<Self, ProtoError> {
        let ok = input.len() <= N.saturating_mul(4)
            && input.chars().count() <= N
            && !input.chars().any(is_forbidden_char)
            && input.trim().len() == input.len()
            && is_nfc(input);
        if ok {
            Ok(Self(input.to_owned()))
        } else {
            Err(ProtoError::BadText)
        }
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<const N: usize> Deref for Text<N> {
    type Target = str;
    fn deref(&self) -> &str {
        &self.0
    }
}
impl<const N: usize> fmt::Debug for Text<N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.0, f)
    }
}
impl<const N: usize> fmt::Display for Text<N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl<const N: usize> Serialize for Text<N> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.0)
    }
}
impl<'de, const N: usize> Deserialize<'de> for Text<N> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V<const N: usize>;
        impl<const N: usize> Visitor<'_> for V<N> {
            type Value = Text<N>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "clean text of at most {N} characters")
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Text<N>, E> {
                Text::strict(v).map_err(E::custom)
            }
        }
        d.deserialize_str(V)
    }
}

/// A list of at most `N` items. Decoding stops with an error at item `N + 1`.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct List<T, const N: usize>(Vec<T>);

impl<T, const N: usize> Default for List<T, N> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<T, const N: usize> List<T, N> {
    /// Fails when there are more than `N` items.
    pub fn new(items: Vec<T>) -> Result<Self, ProtoError> {
        if items.len() <= N {
            Ok(Self(items))
        } else {
            Err(ProtoError::TooLarge {
                actual: items.len(),
                max: N,
            })
        }
    }
    /// Keeps the first `N` items.
    #[must_use]
    pub fn truncated(mut items: Vec<T>) -> Self {
        items.truncate(N);
        Self(items)
    }
    #[must_use]
    pub fn into_vec(self) -> Vec<T> {
        self.0
    }
}
impl<T, const N: usize> Deref for List<T, N> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        &self.0
    }
}
impl<T, const N: usize> IntoIterator for List<T, N> {
    type Item = T;
    type IntoIter = std::vec::IntoIter<T>;
    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter()
    }
}
impl<T: Serialize, const N: usize> Serialize for List<T, N> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(s)
    }
}
impl<'de, T: Deserialize<'de>, const N: usize> Deserialize<'de> for List<T, N> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V<T, const N: usize>(core::marker::PhantomData<T>);
        impl<'de, T: Deserialize<'de>, const N: usize> Visitor<'de> for V<T, N> {
            type Value = List<T, N>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "a list of at most {N} items")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                if seq.size_hint().is_some_and(|n| n > N) {
                    return Err(de::Error::custom("too many items"));
                }
                // Grow as real data arrives; never trust the announced length.
                let mut out = Vec::new();
                while let Some(item) = seq.next_element()? {
                    if out.len() >= N {
                        return Err(de::Error::custom("too many items"));
                    }
                    out.push(item);
                }
                Ok(List(out))
            }
        }
        d.deserialize_seq(V(core::marker::PhantomData))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn strips_bidi_and_control_characters() {
        assert_eq!(Text::<32>::clean(" Al\u{202E}ex\0\n ").as_str(), "Alex");
        assert!(Text::<32>::strict("Al\u{202E}ex").is_err());
        assert!(Text::<3>::strict("four").is_err());
    }

    #[test]
    fn list_rejects_one_too_many() {
        let bytes = postcard::to_stdvec(&vec![1u8, 2, 3]).unwrap();
        assert!(postcard::from_bytes::<List<u8, 2>>(&bytes).is_err());
        assert!(postcard::from_bytes::<List<u8, 3>>(&bytes).is_ok());
    }

    proptest! {
        #[test]
        fn cleaned_text_is_always_accepted_by_strict(s in "\\PC{0,80}|.{0,80}") {
            let c = Text::<32>::clean(&s);
            prop_assert!(Text::<32>::strict(c.as_str()).is_ok(), "{:?}", c);
        }
    }
}
