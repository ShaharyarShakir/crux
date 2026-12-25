//! Recording source builds, and exporting their installations to a cache.
//!
//! An installation can only be published when the platform it was compiled on
//! was recorded at build time; recomputing it later could describe another
//! toolchain than the one that produced the files. The record lives beside the
//! installation, so `installed.toml` and the fingerprint are unchanged.

use super::config::BinaryCacheConfig;
use super::entry::{
    ARCHIVE_FILENAME, ArchiveInfo, EntryKind, MANIFEST_FILENAME, MANIFEST_FORMAT_VERSION,
    MAX_ARCHIVE_BYTES, Manifest, ManifestFile, SIGNATURE_FILENAME, describe, pack, walk,
};
use super::keys::PrivateKey;
use super::platform::{Platform, cache_key, detect};
use super::restore::entry_path;
use super::{BinaryCacheError, sha256_hex};
use crate::build::package_dependencies::BuildDependencies;
use crate::build::pc_relocation::relocate;
use crate::build::systems::BuildSystemKind;
use crate::build::{BuildRequest, BuildResult, CMakeBuildEngine};
use crate::core::filesystem::{unique_temp_suffix, write_atomically};
use crate::install::{INSTALL_METADATA_FILENAME, InstallResult};
use crate::integrate::validation::ValidatedPackageInstallation;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// The record beside a build, and the suffix of the one beside an installation.
const BUILD_RECORD: &str = "binary-cache.toml";
const INSTALL_RECORD_SUFFIX: &str = "build-record.toml";
const RECORD_FORMAT_VERSION: u32 = 1;

#[derive(Debug, Serialize, Deserialize)]
struct BuildRecord {
    format_version: u32,
    fingerprint: String,
    source_checksum: String,
    build_system: String,
    /// Why this build must never be shared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    refusal: Option<String>,
    /// Directories of this build that a published file must not name.
    build_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    platform: Option<Platform>,
}

/// A source build to record.
pub(crate) struct Built<'a> {
    pub project_dir: &'a Path,
    pub build_engine: &'a CMakeBuildEngine,
    pub kind: BuildSystemKind,
    pub request: &'a BuildRequest,
    pub dependencies: &'a BuildDependencies,
    pub local_source: bool,
}

/// `path` as written and with symlinks resolved.
fn spellings(path: &Path) -> impl Iterator<Item = String> {
    [std::path::absolute(path).ok(), fs::canonicalize(path).ok()]
        .into_iter()
        .flatten()
        .filter_map(|path| path.to_str().map(str::to_string))
}

/// Keeps the record beside a build up to date. Call after every source build;
/// a build that was reused keeps the record of when it was compiled.
pub(crate) fn record_build(
    config: &BinaryCacheConfig,
    built: &Built<'_>,
    result: &BuildResult,
) -> Result<(), BinaryCacheError> {
    let path = result.metadata_path.with_file_name(BUILD_RECORD);
    if result.reused_cache {
        return Ok(());
    }
    match fs::remove_file(&path) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err.into()),
        _ => {}
    }
    if !config.records_builds() {
        return Ok(());
    }
    let request = built.request;
    let detected = built
        .build_engine
        .plan(built.kind, request, built.dependencies)
        .map_err(|err| err.to_string())
        .and_then(|plan| {
            if built.local_source {
                Err("its source is a local path, whose contents are not immutable".to_string())
            } else if plan.for_target {
                Err("builds for a named target are not shared".to_string())
            } else if plan.uses_toolchain_file {
                Err("builds using a CMake toolchain file are not shared".to_string())
            } else {
                detect(&plan.toolchain, &request.configuration)
            }
        });
    let (platform, refusal) = match detected {
        Ok(platform) => (Some(platform), None),
        Err(reason) => (None, Some(reason)),
    };
    let build_paths: BTreeSet<String> = [
        Some(built.project_dir),
        Some(request.source_dir.as_path()),
        result.build_dir.parent(),
    ]
    .into_iter()
    .flatten()
    .flat_map(spellings)
    .collect();
    let record = BuildRecord {
        format_version: RECORD_FORMAT_VERSION,
        fingerprint: result.fingerprint.to_string(),
        source_checksum: request.source_checksum.to_string(),
        build_system: match built.kind {
            BuildSystemKind::Cmake => "cmake".to_string(),
            BuildSystemKind::Meson => "meson".to_string(),
        },
        refusal,
        build_paths: build_paths.into_iter().collect(),
        platform,
    };
    let text = toml::to_string(&record).map_err(io::Error::other)?;
    write_atomically(&path, text.as_bytes())?;
    Ok(())
}

fn install_record_path(install_dir: &Path) -> PathBuf {
    let mut name = install_dir.file_name().unwrap_or_default().to_os_string();
    name.push(".");
    name.push(INSTALL_RECORD_SUFFIX);
    install_dir.with_file_name(name)
}

/// Carries the build's record over to a newly published installation.
pub(crate) fn record_install(
    build: &BuildResult,
    install: &InstallResult,
) -> Result<(), BinaryCacheError> {
    if install.reused_install {
        return Ok(());
    }
    let destination = install_record_path(&install.install_dir);
    match fs::read(build.metadata_path.with_file_name(BUILD_RECORD)) {
        Ok(record) => write_atomically(&destination, &record)?,
        Err(err) if err.kind() == io::ErrorKind::NotFound => match fs::remove_file(destination) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err.into()),
            _ => {}
        },
        Err(err) => return Err(err.into()),
    }
    Ok(())
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty()
        && haystack
            .windows(needle.len())
            .any(|window| window[0] == needle[0] && window == needle)
}

/// Fails when a file or symlink names a directory of the build, staging or
/// project. A `.pc` prefix that the existing relocation rewrites is accepted.
fn check_paths(
    install_dir: &Path,
    files: &[ManifestFile],
    build_paths: &[String],
) -> Result<(), BinaryCacheError> {
    for file in files {
        let path = install_dir.join(&file.path);
        let content = match file.kind {
            EntryKind::Symlink => {
                let target = fs::read_link(&path)?;
                if target.is_absolute() {
                    return Err(BinaryCacheError::Unpublishable(format!(
                        "'{}' is a symlink to an absolute path",
                        file.path
                    )));
                }
                target.into_os_string().into_encoded_bytes()
            }
            EntryKind::File => {
                let content = fs::read(&path)?;
                match std::str::from_utf8(&content) {
                    Ok(text) if file.path.ends_with(".pc") => {
                        let installed =
                            |below: &str| install_dir.join(below.trim_start_matches('/')).exists();
                        relocate(text, "/crux-relocated", &installed)
                            .map_or(content, String::into_bytes)
                    }
                    _ => content,
                }
            }
        };
        if let Some(found) = build_paths
            .iter()
            .filter(|path| path.len() > 1)
            .find(|path| contains(&content, path.as_bytes()))
        {
            return Err(BinaryCacheError::Unpublishable(format!(
                "'{}' contains the build machine's path '{found}', which would break or \
                 mislead a consumer",
                file.path
            )));
        }
    }
    Ok(())
}

/// The inventory of `installation`, which must be all its directory holds.
fn inventory(
    installation: &ValidatedPackageInstallation,
) -> Result<Vec<ManifestFile>, BinaryCacheError> {
    let dir = &installation.install_dir;
    let listed: BTreeSet<&Path> = installation
        .metadata
        .installed_files
        .iter()
        .map(|file| file.relative_path.as_path())
        .collect();
    let (on_disk, _) = walk(dir)?;
    if let Some(extra) = on_disk.iter().find(|path| {
        path.as_path() != Path::new(INSTALL_METADATA_FILENAME) && !listed.contains(path.as_path())
    }) {
        return Err(BinaryCacheError::Unpublishable(format!(
            "'{}' is not in the installation's inventory (hidden files are not listed)",
            extra.display()
        )));
    }
    listed.iter().map(|path| describe(dir, path)).collect()
}

/// What happened to one exported installation.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Exported {
    Written(String),
    Unchanged(String),
}

/// Writes the signed entry of `installation` into the cache directory.
pub(crate) fn export(
    installation: &ValidatedPackageInstallation,
    project_dir: &Path,
    cache_dir: &Path,
    key: &PrivateKey,
) -> Result<Exported, BinaryCacheError> {
    let refuse = BinaryCacheError::Unpublishable;
    let record: BuildRecord = fs::read_to_string(install_record_path(&installation.install_dir))
        .ok()
        .and_then(|text| toml::from_str(&text).ok())
        .filter(|record: &BuildRecord| {
            record.format_version == RECORD_FORMAT_VERSION
                && record.fingerprint == installation.fingerprint.as_str()
        })
        .ok_or_else(|| {
            refuse(
                "its build was not recorded; enable 'record_builds' in binary-cache.toml and \
                 run 'crux install --force'"
                    .to_string(),
            )
        })?;
    if let Some(reason) = record.refusal {
        return Err(refuse(reason));
    }
    let platform = record
        .platform
        .ok_or_else(|| refuse("its build record names no platform".to_string()))?;

    let files = inventory(installation)?;
    let mut build_paths = record.build_paths;
    build_paths.extend(spellings(project_dir));
    check_paths(&installation.install_dir, &files, &build_paths)?;

    let id = &installation.package_id;
    let cache_key = cache_key(&record.fingerprint, &record.build_system, &platform);
    let entry = cache_dir.join(entry_path(
        id.name().as_str(),
        &id.version().to_string(),
        &cache_key,
    ));
    let parent = entry.parent().unwrap_or(cache_dir);
    fs::create_dir_all(parent)?;
    let temp = parent.join(format!(".tmp-{}", unique_temp_suffix()));
    fs::create_dir(&temp)?;

    let result = (|| {
        let archive_path = temp.join(ARCHIVE_FILENAME);
        let mut archive = fs::File::create(&archive_path)?;
        pack(&installation.install_dir, &files, &mut archive)?;
        archive.sync_all()?;
        let archive = fs::read(&archive_path)?;
        if archive.len() as u64 > MAX_ARCHIVE_BYTES {
            return Err(refuse("its archive exceeds the size limit".to_string()));
        }
        let manifest = Manifest {
            format_version: MANIFEST_FORMAT_VERSION,
            package_name: id.name().to_string(),
            package_version: id.version().to_string(),
            profile: installation.profile,
            source_checksum: record.source_checksum,
            build_system: record.build_system,
            build_fingerprint: record.fingerprint,
            cache_key: cache_key.clone(),
            crux_version: env!("CARGO_PKG_VERSION").to_string(),
            public_key_id: key.id(),
            platform,
            archive: ArchiveInfo {
                size_bytes: archive.len() as u64,
                sha256: sha256_hex(&archive),
            },
            files,
        };
        let manifest = manifest.to_bytes()?;
        // Consumers refuse what they could not parse within their limits.
        Manifest::parse(&manifest)?;
        let signature = format!("{}\n", key.sign(&manifest));
        write_atomically(&temp.join(MANIFEST_FILENAME), &manifest)?;
        write_atomically(&temp.join(SIGNATURE_FILENAME), signature.as_bytes())?;

        let same = [MANIFEST_FILENAME, SIGNATURE_FILENAME, ARCHIVE_FILENAME]
            .iter()
            .all(|name| fs::read(entry.join(name)).ok() == fs::read(temp.join(name)).ok());
        if same {
            return Ok(Exported::Unchanged(cache_key.clone()));
        }
        let old = parent.join(format!(".old-{}", unique_temp_suffix()));
        let replaced = entry.symlink_metadata().is_ok();
        if replaced {
            fs::rename(&entry, &old)?;
        }
        if let Err(err) = fs::rename(&temp, &entry) {
            if replaced {
                let _ = fs::rename(&old, &entry);
            }
            return Err(err.into());
        }
        if replaced {
            let _ = fs::remove_dir_all(old);
        }
        Ok(Exported::Written(cache_key.clone()))
    })();
    let _ = fs::remove_dir_all(&temp);
    result
}
