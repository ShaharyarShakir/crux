//! A cache entry: a manifest, its signature and an archive of the installation.
//!
//! All three are a pure function of the installation, its platform and the
//! signing key: no timestamps, user names, host names or absolute paths.

use super::platform::{Platform, cache_key};
use super::{BinaryCacheError, sha256_hex, to_hex};
use crate::build::BuildProfile;
use crate::source::{
    ArchiveFormat, DEFAULT_MAX_FILES, DEFAULT_MAX_UNCOMPRESSED_BYTES, ExtractionLimits,
    extract_archive, sanitize_entry_path,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

pub const MANIFEST_FORMAT_VERSION: u32 = 1;
pub const MANIFEST_FILENAME: &str = "manifest.toml";
pub const SIGNATURE_FILENAME: &str = "manifest.sig";
pub const ARCHIVE_FILENAME: &str = "archive.tar.gz";

pub const MAX_MANIFEST_BYTES: u64 = 8 * 1024 * 1024;
pub const MAX_SIGNATURE_BYTES: u64 = 256;
pub const MAX_ARCHIVE_BYTES: u64 = crate::source::DEFAULT_MAX_DOWNLOAD_BYTES;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EntryKind {
    File,
    Symlink,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManifestFile {
    pub path: String,
    pub kind: EntryKind,
    pub size_bytes: u64,
    pub executable: bool,
    /// Of the contents of a file, or of the target text of a symlink.
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArchiveInfo {
    pub size_bytes: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub format_version: u32,
    pub package_name: String,
    pub package_version: String,
    pub profile: BuildProfile,
    pub source_checksum: String,
    pub build_system: String,
    pub build_fingerprint: String,
    pub cache_key: String,
    pub crux_version: String,
    pub public_key_id: String,
    pub platform: Platform,
    pub archive: ArchiveInfo,
    pub files: Vec<ManifestFile>,
}

impl Manifest {
    /// Parses verified manifest bytes and checks that they are self-consistent
    /// and within the extraction limits.
    pub fn parse(bytes: &[u8]) -> Result<Self, BinaryCacheError> {
        let reject = |msg: String| BinaryCacheError::Rejected(format!("manifest {msg}"));
        let text = std::str::from_utf8(bytes).map_err(|_| reject("is not UTF-8".into()))?;
        let manifest: Self = toml::from_str(text)
            .map_err(|err| reject(format!("cannot be parsed: {}", err.message())))?;
        if manifest.format_version != MANIFEST_FORMAT_VERSION {
            return Err(reject(format!(
                "has unsupported format version {}",
                manifest.format_version
            )));
        }
        if manifest.cache_key
            != cache_key(
                &manifest.build_fingerprint,
                &manifest.build_system,
                &manifest.platform,
            )
        {
            return Err(reject("cache key does not match its own fields".into()));
        }
        if manifest.files.is_empty() || manifest.files.len() > DEFAULT_MAX_FILES {
            return Err(reject("lists no files or too many".into()));
        }
        let total = manifest
            .files
            .iter()
            .try_fold(0u64, |sum, file| sum.checked_add(file.size_bytes));
        if total.is_none_or(|total| total > DEFAULT_MAX_UNCOMPRESSED_BYTES)
            || manifest.archive.size_bytes > MAX_ARCHIVE_BYTES
        {
            return Err(reject("exceeds the size limits".into()));
        }
        let mut seen = BTreeSet::new();
        for file in &manifest.files {
            let path = Path::new(&file.path);
            let clean = sanitize_entry_path(path)
                .map_err(|err| reject(format!("has an unsafe path: {err}")))?;
            // Hidden entries and `installed.toml` are never part of an inventory.
            if clean.as_os_str() != path.as_os_str()
                || clean.components().any(|c| {
                    let name = c.as_os_str().to_string_lossy();
                    name.starts_with('.') || name == crate::install::INSTALL_METADATA_FILENAME
                })
                || !seen.insert(clean)
            {
                return Err(reject(format!("has an illegal path '{}'", file.path)));
            }
        }
        Ok(manifest)
    }

    pub fn to_bytes(&self) -> Result<Vec<u8>, BinaryCacheError> {
        toml::to_string(self)
            .map(String::into_bytes)
            .map_err(|err| BinaryCacheError::Unpublishable(format!("cannot write manifest: {err}")))
    }
}

#[cfg(unix)]
fn is_executable(meta: &fs::Metadata) -> bool {
    std::os::unix::fs::PermissionsExt::mode(&meta.permissions()) & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable(_: &fs::Metadata) -> bool {
    false
}

fn file_sha256(path: &Path) -> Result<String, BinaryCacheError> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    std::io::copy(&mut file, &mut hasher)?;
    Ok(to_hex(&hasher.finalize()))
}

/// The manifest line of `relative` below `root`.
pub(crate) fn describe(root: &Path, relative: &Path) -> Result<ManifestFile, BinaryCacheError> {
    let path = root.join(relative);
    let meta = fs::symlink_metadata(&path)?;
    let name = relative.to_str().ok_or_else(|| {
        BinaryCacheError::Unpublishable(format!("'{}' is not UTF-8", relative.display()))
    })?;
    let (kind, size_bytes, executable, sha256) = if meta.file_type().is_symlink() {
        let target = fs::read_link(&path)?;
        let target = target.as_os_str().as_encoded_bytes();
        (
            EntryKind::Symlink,
            target.len() as u64,
            false,
            sha256_hex(target),
        )
    } else if meta.is_file() {
        (
            EntryKind::File,
            meta.len(),
            is_executable(&meta),
            file_sha256(&path)?,
        )
    } else {
        return Err(BinaryCacheError::Rejected(format!(
            "'{name}' is not a file or symlink"
        )));
    };
    Ok(ManifestFile {
        path: name.to_string(),
        kind,
        size_bytes,
        executable,
        sha256,
    })
}

/// Every non-directory below `root`, and every directory.
pub(crate) fn walk(root: &Path) -> Result<(Vec<PathBuf>, Vec<PathBuf>), BinaryCacheError> {
    let (mut files, mut dirs) = (Vec::new(), Vec::new());
    let mut pending = vec![PathBuf::new()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(root.join(&dir))? {
            let entry = entry?;
            let relative = dir.join(entry.file_name());
            if entry.file_type()?.is_dir() {
                dirs.push(relative.clone());
                pending.push(relative);
            } else {
                files.push(relative);
            }
        }
    }
    files.sort();
    Ok((files, dirs))
}

/// Writes the reproducible archive of `files` (described below `root`).
pub(crate) fn pack(
    root: &Path,
    files: &[ManifestFile],
    out: &mut dyn Write,
) -> Result<(), BinaryCacheError> {
    let gz = flate2::GzBuilder::new()
        .mtime(0)
        .write(out, flate2::Compression::default());
    let mut tar = tar::Builder::new(gz);
    for file in files {
        let mut header = tar::Header::new_gnu();
        header.set_mtime(0);
        header.set_uid(0);
        header.set_gid(0);
        let path = root.join(&file.path);
        match file.kind {
            EntryKind::Symlink => {
                header.set_entry_type(tar::EntryType::Symlink);
                header.set_mode(0o777);
                header.set_size(0);
                tar.append_link(&mut header, &file.path, fs::read_link(&path)?)?;
            }
            EntryKind::File => {
                header.set_entry_type(tar::EntryType::Regular);
                header.set_mode(if file.executable { 0o755 } else { 0o644 });
                header.set_size(file.size_bytes);
                let source = fs::File::open(&path)?.take(file.size_bytes);
                tar.append_data(&mut header, &file.path, source)?;
            }
        }
    }
    tar.into_inner()?.finish()?;
    Ok(())
}

/// Extracts the verified `archive` into the empty directory `into` and checks
/// that the result is exactly the inventory of `manifest`.
pub(crate) fn extract_and_check(
    manifest: &Manifest,
    archive: &Path,
    into: &Path,
) -> Result<(), BinaryCacheError> {
    let reject = BinaryCacheError::Rejected;
    let limits = ExtractionLimits {
        max_uncompressed_bytes: manifest.files.iter().map(|f| f.size_bytes).sum(),
        max_files: manifest.files.len(),
    };
    extract_archive(archive, into, ArchiveFormat::TarGz, &limits)
        .map_err(|err| reject(err.to_string()))?;

    let mut expected: BTreeMap<PathBuf, &ManifestFile> = manifest
        .files
        .iter()
        .map(|file| (PathBuf::from(&file.path), file))
        .collect();
    let parents: BTreeSet<&Path> = expected
        .keys()
        .flat_map(|path| path.ancestors().skip(1))
        .collect();
    let (files, dirs) = walk(into)?;
    if let Some(extra) = dirs.iter().find(|dir| !parents.contains(dir.as_path())) {
        return Err(reject(format!(
            "archive holds an unlisted directory '{}'",
            extra.display()
        )));
    }
    for relative in files {
        let Some(wanted) = expected.remove(&relative) else {
            return Err(reject(format!(
                "archive holds an unlisted file '{}'",
                relative.display()
            )));
        };
        if describe(into, &relative)? != *wanted {
            return Err(reject(format!(
                "'{}' differs from the manifest",
                wanted.path
            )));
        }
    }
    match expected.keys().next() {
        Some(missing) => Err(reject(format!(
            "archive is missing '{}'",
            missing.display()
        ))),
        None => Ok(()),
    }
}
