//! The Background Image: its identity, and on the desktop the private copies it names.

#[cfg(feature = "desktop")]
mod store;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
#[cfg(all(test, feature = "desktop"))]
pub(crate) use store::testing;
#[cfg(feature = "desktop")]
pub(crate) use store::{
    BackgroundImageError, BackgroundImageStore, Discarded, ImageInspector, LoadedBackgroundImage,
    MAXIMUM_BYTES,
};

/// The digest naming one retained copy.
#[derive(Clone, Copy, Eq, Hash, PartialEq)]
pub(crate) struct BackgroundImageId([u8; 32]);

impl BackgroundImageId {
    fn hex(self) -> String {
        self.0.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    fn parse(text: &str) -> Option<Self> {
        if text.len() != 64
            || !text
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        {
            return None;
        }
        let mut digest = [0; 32];
        for (index, byte) in digest.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&text[index * 2..index * 2 + 2], 16).ok()?;
        }
        Some(Self(digest))
    }
}

impl std::fmt::Debug for BackgroundImageId {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "BackgroundImageId({})", self.hex())
    }
}

impl Serialize for BackgroundImageId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.hex())
    }
}

impl<'de> Deserialize<'de> for BackgroundImageId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Self::parse(&text)
            .ok_or_else(|| serde::de::Error::custom("expected 64 lowercase hexadecimal digits"))
    }
}
