//! Signed prebuilt dependency installations.
//!
//! A dependency built with identical inputs can be installed from a signed
//! archive instead of being compiled again. Building from source is the
//! default and the fallback: the feature is off until the user-level
//! configuration names a cache and a trusted key.
//!
//! * [`config`]: the user-level `binary-cache.toml` and the CLI switches.
//! * [`keys`]: Ed25519 key files, signing and verification.
//! * [`platform`]: what the build fingerprint does not say about a machine.
//! * [`entry`]: the manifest, the archive and checks of an extracted tree.
//! * [`location`]: reading a cache directory or a static `https://` site.
//! * [`restore`]: installing from a cache.
//! * [`publish`]: recording source builds and exporting them.
//! * [`cli`]: `crux cache`.

pub mod cli;
pub mod config;
pub mod entry;
pub mod keys;
pub mod location;
pub mod platform;
pub(crate) mod publish;
pub(crate) mod restore;
pub(crate) mod session;

use std::fmt;

/// Why a cache operation failed. Messages never contain private key material.
#[derive(Debug)]
pub enum BinaryCacheError {
    Config(String),
    Key(String),
    /// A cache entry that must not be used.
    Rejected(String),
    /// A location that cannot be read.
    Unreachable(String),
    /// An installation that must not be published.
    Unpublishable(String),
    Io(std::io::Error),
}

impl fmt::Display for BinaryCacheError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(msg) => write!(f, "binary cache configuration: {msg}"),
            Self::Key(msg) => write!(f, "binary cache key: {msg}"),
            Self::Rejected(msg) | Self::Unreachable(msg) | Self::Unpublishable(msg) => {
                f.write_str(msg)
            }
            Self::Io(err) => write!(f, "binary cache I/O error: {err}"),
        }
    }
}

impl std::error::Error for BinaryCacheError {}

impl From<std::io::Error> for BinaryCacheError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}

/// Lower-case hex of `bytes`.
pub(crate) fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The bytes of a string of exactly `N * 2` hex digits.
pub(crate) fn from_hex<const N: usize>(text: &str) -> Option<[u8; N]> {
    if text.len() != N * 2 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut bytes = [0u8; N];
    for (index, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[index * 2..index * 2 + 2], 16).ok()?;
    }
    Some(bytes)
}

/// Hex SHA-256 of `bytes`.
pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest;
    to_hex(&sha2::Sha256::digest(bytes))
}
