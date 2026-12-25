//! Ed25519 key files, signing and verification (`ed25519-dalek`).
//!
//! A public key is written `ed25519:<64 hex>`; its id is the first 32 hex
//! digits of the SHA-256 of the key. A private key file holds the 32-byte seed
//! as `crux-ed25519-private:<64 hex>` and is never echoed in any message.

use super::{BinaryCacheError, from_hex, sha256_hex, to_hex};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

const PUBLIC_PREFIX: &str = "ed25519:";
const PRIVATE_PREFIX: &str = "crux-ed25519-private:";

fn key_id(key: &VerifyingKey) -> String {
    sha256_hex(key.as_bytes())[..32].to_string()
}

/// A public key the user trusts.
#[derive(Debug, Clone)]
pub struct TrustedKey {
    key: VerifyingKey,
    id: String,
}

impl TrustedKey {
    pub fn parse(text: &str) -> Result<Self, BinaryCacheError> {
        let invalid = || {
            BinaryCacheError::Key(
                "a public key must be written 'ed25519:<64 hex digits>'".to_string(),
            )
        };
        let bytes = text
            .trim()
            .strip_prefix(PUBLIC_PREFIX)
            .and_then(from_hex::<32>)
            .ok_or_else(invalid)?;
        let key = VerifyingKey::from_bytes(&bytes).map_err(|_| invalid())?;
        Ok(Self {
            id: key_id(&key),
            key,
        })
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    /// Whether `signature` (hex) is this key's signature of exactly `message`.
    pub fn verifies(&self, message: &[u8], signature: &str) -> bool {
        from_hex::<64>(signature.trim()).is_some_and(|bytes| {
            self.key
                .verify_strict(message, &Signature::from_bytes(&bytes))
                .is_ok()
        })
    }
}

/// A private key loaded for signing.
pub struct PrivateKey(SigningKey);

impl PrivateKey {
    pub fn load(path: &Path) -> Result<Self, BinaryCacheError> {
        let fail = |msg: &str| BinaryCacheError::Key(format!("'{}': {msg}", path.display()));
        let file = fs::File::open(path).map_err(|err| fail(&err.to_string()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if file.metadata()?.permissions().mode() & 0o077 != 0 {
                return Err(fail(
                    "other users can access this private key; run 'chmod 600' on it",
                ));
            }
        }
        let mut text = String::new();
        file.take(1024)
            .read_to_string(&mut text)
            .map_err(|_| fail("not a private key file"))?;
        text.trim()
            .strip_prefix(PRIVATE_PREFIX)
            .and_then(from_hex::<32>)
            .map(|seed| Self(SigningKey::from_bytes(&seed)))
            .ok_or_else(|| fail("not a private key file"))
    }

    pub fn id(&self) -> String {
        key_id(&self.0.verifying_key())
    }

    pub fn public(&self) -> String {
        format!(
            "{PUBLIC_PREFIX}{}",
            to_hex(self.0.verifying_key().as_bytes())
        )
    }

    pub fn sign(&self, message: &[u8]) -> String {
        to_hex(&self.0.sign(message).to_bytes())
    }
}

fn random_seed() -> Result<[u8; 32], BinaryCacheError> {
    if !cfg!(unix) {
        return Err(BinaryCacheError::Key(
            "key generation needs /dev/urandom".to_string(),
        ));
    }
    let mut seed = [0u8; 32];
    fs::File::open("/dev/urandom")?.read_exact(&mut seed)?;
    Ok(seed)
}

/// The public key file written next to the private key at `path`.
pub fn public_key_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".pub");
    PathBuf::from(name)
}

fn create_new(path: &Path, mode: u32, content: &str) -> Result<(), BinaryCacheError> {
    let fail = |err: std::io::Error| {
        BinaryCacheError::Key(if err.kind() == std::io::ErrorKind::AlreadyExists {
            format!("'{}' already exists; not overwriting it", path.display())
        } else {
            format!("cannot create '{}': {err}", path.display())
        })
    };
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, mode);
    #[cfg(not(unix))]
    let _ = mode;
    let mut file = options.open(path).map_err(fail)?;
    file.write_all(content.as_bytes()).map_err(fail)?;
    file.sync_all().map_err(fail)
}

/// Creates a key pair: the private key at `path` (mode 0600) and the public
/// key at `<path>.pub`. Neither file may exist. Returns the public key.
pub fn generate(path: &Path) -> Result<TrustedKey, BinaryCacheError> {
    let public_path = public_key_path(path);
    if public_path.symlink_metadata().is_ok() {
        return Err(BinaryCacheError::Key(format!(
            "'{}' already exists; not overwriting it",
            public_path.display()
        )));
    }
    let key = PrivateKey(SigningKey::from_bytes(&random_seed()?));
    create_new(
        path,
        0o600,
        &format!("{PRIVATE_PREFIX}{}\n", to_hex(&key.0.to_bytes())),
    )?;
    create_new(&public_path, 0o644, &format!("{}\n", key.public()))?;
    TrustedKey::parse(&key.public())
}
