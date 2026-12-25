//! Installing a dependency from a binary cache.
//!
//! Order of checks: the manifest and signature are read with a size limit; the
//! signature is verified against a trusted key; only then is the manifest
//! parsed and every identity field compared with what this build needs; the
//! archive is read up to the size the manifest names, its size and digest are
//! checked; only then is it extracted, compared with the inventory and
//! published.

use super::config::BinaryCacheConfig;
use super::entry::{
    ARCHIVE_FILENAME, MANIFEST_FILENAME, MAX_MANIFEST_BYTES, MAX_SIGNATURE_BYTES, Manifest,
    SIGNATURE_FILENAME, extract_and_check,
};
use super::keys::TrustedKey;
use super::location::Location;
use super::platform::{Platform, cache_key, detect};
use super::{BinaryCacheError, to_hex};
use crate::build::package_dependencies::BuildDependencies;
use crate::build::systems::BuildSystemKind;
use crate::build::{BuildRequest, CMakeBuildEngine};
use crate::cli::CliError;
use crate::core::filesystem::unique_temp_suffix;
use crate::install::current::{CURRENT_RECORD_FORMAT_VERSION, CurrentInstallation};
use crate::install::engine::StagingGuard;
use crate::install::{
    BinaryCacheOrigin, CMakeInstallEngine, CURRENT_INSTALL_METADATA_VERSION,
    INSTALL_METADATA_FILENAME, InstallMetadata, InstallResult, read_binary_cache_origin,
    scan_staging_dir,
};
use crate::source::UreqHttpTransport;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::sync::Mutex;

/// One dependency about to be built.
pub(crate) struct Candidate<'a> {
    pub build_engine: &'a CMakeBuildEngine,
    pub install_engine: &'a CMakeInstallEngine,
    pub kind: BuildSystemKind,
    pub request: &'a BuildRequest,
    pub dependencies: &'a BuildDependencies,
    /// Sources from a local path are mutable and never shared.
    pub local_source: bool,
    /// `--force` asks for a build from source.
    pub force: bool,
}

/// Everything an acceptable entry has to say.
struct Wanted<'a> {
    request: &'a BuildRequest,
    fingerprint: &'a str,
    build_system: &'a str,
    cache_key: &'a str,
    platform: &'a Platform,
}

impl Wanted<'_> {
    fn check(&self, manifest: &Manifest) -> Result<(), BinaryCacheError> {
        let id = &self.request.package_id;
        let checksum = self.request.source_checksum.to_string();
        for (field, matches) in [
            ("package name", manifest.package_name == id.name().as_str()),
            (
                "package version",
                manifest.package_version == id.version().to_string(),
            ),
            (
                "profile",
                manifest.profile == self.request.configuration.profile,
            ),
            ("source checksum", manifest.source_checksum == checksum),
            ("build system", manifest.build_system == self.build_system),
            (
                "build fingerprint",
                manifest.build_fingerprint == self.fingerprint,
            ),
            ("platform", manifest.platform == *self.platform),
            ("cache key", manifest.cache_key == self.cache_key),
        ] {
            if !matches {
                return Err(BinaryCacheError::Rejected(format!(
                    "the entry's {field} is not the one this build needs"
                )));
            }
        }
        Ok(())
    }
}

/// Where an entry lives below a cache.
pub(crate) fn entry_path(name: &str, version: &str, cache_key: &str) -> String {
    let digest = cache_key.strip_prefix("sha256:").unwrap_or(cache_key);
    format!("v1/{name}/{version}/{digest}")
}

/// Locations that already failed in this process, so that an unreachable cache
/// costs one timeout and not one per package.
static UNREACHABLE: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

/// The entry at `directory` of `cache`, checked in the order above and
/// extracted into `staging/root`; `None` for a miss. `accept` compares the
/// signed manifest with what is needed, before the archive is read.
pub(super) fn open_entry(
    cache: &Location,
    directory: &str,
    trusted_keys: &[TrustedKey],
    staging: &Path,
    accept: &dyn Fn(&Manifest) -> Result<(), BinaryCacheError>,
) -> Result<Option<Manifest>, BinaryCacheError> {
    let transport = UreqHttpTransport;
    let read = |file: &str, max: u64| -> Result<Option<Vec<u8>>, BinaryCacheError> {
        let mut bytes = Vec::new();
        let found = cache.fetch(&format!("{directory}/{file}"), max, &mut bytes, &transport)?;
        Ok(found.then_some(bytes))
    };
    let missing = |file: &str| BinaryCacheError::Rejected(format!("the entry has no '{file}'"));

    let Some(manifest_bytes) = read(MANIFEST_FILENAME, MAX_MANIFEST_BYTES)? else {
        return Ok(None);
    };
    let signature = read(SIGNATURE_FILENAME, MAX_SIGNATURE_BYTES)?
        .ok_or_else(|| missing(SIGNATURE_FILENAME))?;
    let signature = String::from_utf8_lossy(&signature);
    let Some(key) = trusted_keys
        .iter()
        .find(|key| key.verifies(&manifest_bytes, &signature))
    else {
        return Err(BinaryCacheError::Rejected(
            "the manifest is not signed by a trusted key".to_string(),
        ));
    };
    let manifest = Manifest::parse(&manifest_bytes)?;
    if manifest.public_key_id != key.id() {
        return Err(BinaryCacheError::Rejected(
            "the manifest names another key than the one that signed it".to_string(),
        ));
    }
    accept(&manifest)?;

    let archive = staging.join("archive");
    let mut file = fs::File::create(&archive)?;
    let size = manifest.archive.size_bytes;
    if !cache.fetch(
        &format!("{directory}/{ARCHIVE_FILENAME}"),
        size,
        &mut file,
        &transport,
    )? {
        return Err(missing(ARCHIVE_FILENAME));
    }
    file.flush()?;
    drop(file);
    let mut hasher = Sha256::new();
    let read_size = io::copy(&mut fs::File::open(&archive)?, &mut hasher)?;
    if read_size != size || to_hex(&hasher.finalize()) != manifest.archive.sha256 {
        return Err(BinaryCacheError::Rejected(
            "the archive's size or SHA-256 does not match the manifest".to_string(),
        ));
    }
    extract_and_check(&manifest, &archive, &staging.join("root"))?;
    fs::remove_file(archive)?;
    Ok(Some(manifest))
}

fn fail<E: Write + ?Sized>(stderr: &mut E, message: String) -> CliError {
    writeln!(stderr, "error: {message}").ok();
    CliError::General(format!("error: {message}"))
}

/// Installs the candidate without compiling it, when the cache is enabled and
/// holds an acceptable entry. `Ok(None)` means: build from source.
pub(crate) fn try_restore<E: Write + ?Sized>(
    config: &BinaryCacheConfig,
    candidate: &Candidate<'_>,
    stderr: &mut E,
) -> Result<Option<InstallResult>, CliError> {
    if !config.enabled() || candidate.force || candidate.local_source {
        return Ok(None);
    }
    let request = candidate.request;
    let id = &request.package_id;
    // Anything that fails here fails again, with its own diagnosis, in the
    // source build.
    let Ok(plan) = candidate
        .build_engine
        .plan(candidate.kind, request, candidate.dependencies)
    else {
        return Ok(None);
    };
    let dest = candidate
        .install_engine
        .destination_dir(id, &plan.fingerprint);
    let origin = read_binary_cache_origin(&dest);
    // An installation built here is left to the source path, which reuses it.
    if (dest.exists() && origin.is_none()) || plan.uses_toolchain_file || plan.for_target {
        return Ok(None);
    }
    let Ok(platform) = detect(&plan.toolchain, &request.configuration) else {
        return Ok(None);
    };
    let build_system = match candidate.kind {
        BuildSystemKind::Cmake => "cmake",
        BuildSystemKind::Meson => "meson",
    };
    let key = cache_key(plan.fingerprint.as_str(), build_system, &platform);
    let record = || CurrentInstallation {
        format_version: CURRENT_RECORD_FORMAT_VERSION,
        package_name: id.name().to_string(),
        package_version: id.version().to_string(),
        profile: request.configuration.profile,
        fingerprint: plan.fingerprint.clone(),
        source_checksum: Some(request.source_checksum.to_string()),
        dependencies: candidate.dependencies.record(),
        environment_digest: Some(plan.environment_digest.to_string()),
    };
    let installed = |result: InstallResult| {
        CMakeInstallEngine::write_current(&result.install_dir, record())
            .map_err(|err| CliError::Install(Box::new(err)))?;
        Ok(Some(result))
    };

    // Already installed from a cache, by a signer that is still trusted.
    if let Some(origin) = &origin
        && origin.cache_key == key
        && config.trusts(&origin.key_id)
    {
        let build_result = expected_result(request, &plan.fingerprint);
        if let Some(result) = candidate.install_engine.check_existing_cache(
            &build_result,
            &dest,
            &dest.join(INSTALL_METADATA_FILENAME),
        ) {
            return installed(result);
        }
    }
    if candidate.build_engine.is_fresh_with_dependencies(
        candidate.kind,
        request,
        candidate.dependencies,
    ) {
        return Ok(None);
    }

    let wanted = Wanted {
        request,
        fingerprint: plan.fingerprint.as_str(),
        build_system,
        cache_key: &key,
        platform: &platform,
    };
    let directory = entry_path(id.name().as_str(), &id.version().to_string(), &key);
    let staging_root = candidate.install_engine.staging_root();
    for cache in &config.caches {
        let location = cache.to_string();
        if UNREACHABLE.lock().is_ok_and(|set| set.contains(&location)) {
            continue;
        }
        let unique = format!("binary_{}_{}", id.name(), unique_temp_suffix());
        let staging = staging_root.join(&unique);
        fs::create_dir_all(&staging)?;
        let _guard = StagingGuard {
            path: &staging,
            active: true,
        };
        match open_entry(
            cache,
            &directory,
            &config.trusted_keys,
            &staging,
            &|manifest| wanted.check(manifest),
        ) {
            Ok(Some(manifest)) => {
                let origin = BinaryCacheOrigin {
                    key_id: manifest.public_key_id,
                    cache_key: key.clone(),
                };
                let result = publish_entry(
                    &staging.join("root"),
                    &dest,
                    request,
                    &plan.fingerprint,
                    &origin,
                    &unique,
                )
                .map_err(|err| fail(stderr, format!("cannot install '{id}': {err}")))?;
                return installed(result);
            }
            Ok(None) => {}
            Err(BinaryCacheError::Unreachable(reason)) => {
                writeln!(
                    stderr,
                    "warning: binary cache '{location}' is unreachable: {reason}"
                )?;
                if let Ok(mut set) = UNREACHABLE.lock() {
                    set.insert(location);
                }
            }
            Err(BinaryCacheError::Rejected(reason)) => {
                let message =
                    format!("rejected the binary cache entry for '{id}' in '{location}': {reason}");
                if config.strict {
                    return Err(fail(stderr, message));
                }
                writeln!(stderr, "warning: {message}; it will not be used")?;
            }
            Err(err) => {
                writeln!(
                    stderr,
                    "warning: cannot use binary cache '{location}' for '{id}': {err}"
                )?;
            }
        }
    }
    Ok(None)
}

/// The installation a build of `request` would be, for validating it on disk.
fn expected_result(
    request: &BuildRequest,
    fingerprint: &crate::build::BuildFingerprint,
) -> crate::install::InstallRequest {
    crate::install::InstallRequest::new(crate::build::BuildResult {
        package_id: request.package_id.clone(),
        fingerprint: fingerprint.clone(),
        source_dir: request.source_dir.clone(),
        build_dir: Default::default(),
        logs_dir: Default::default(),
        configure_log_path: Default::default(),
        build_log_path: Default::default(),
        metadata_path: Default::default(),
        artifacts: Vec::new(),
        profile: request.configuration.profile,
        duration: Default::default(),
        reused_cache: false,
    })
}

fn publish_entry(
    root: &Path,
    dest: &Path,
    request: &BuildRequest,
    fingerprint: &crate::build::BuildFingerprint,
    origin: &BinaryCacheOrigin,
    unique: &str,
) -> Result<InstallResult, BinaryCacheError> {
    let install =
        |err: crate::install::InstallError| BinaryCacheError::Io(io::Error::other(err.to_string()));
    let (installed_files, total_size_bytes) = scan_staging_dir(root).map_err(install)?;
    let metadata = InstallMetadata {
        format_version: CURRENT_INSTALL_METADATA_VERSION,
        package_name: request.package_id.name().to_string(),
        package_version: request.package_id.version().to_string(),
        fingerprint: fingerprint.clone(),
        profile: request.configuration.profile,
        installed_files: installed_files.clone(),
        total_size_bytes,
        success: true,
        installed_at: None,
    };
    let path = CMakeInstallEngine::write_metadata_atomically(root, &metadata).map_err(install)?;
    let table = toml::to_string(origin).map_err(io::Error::other)?;
    let mut file = fs::OpenOptions::new().append(true).open(path)?;
    write!(file, "\n[binary_cache]\n{table}")?;
    file.sync_data()?;
    CMakeInstallEngine::publish_staged(root, dest, request.configuration.profile, unique)
        .map_err(install)?;
    Ok(InstallResult {
        package_id: request.package_id.clone(),
        fingerprint: fingerprint.clone(),
        install_dir: dest.to_path_buf(),
        metadata_path: dest.join(INSTALL_METADATA_FILENAME),
        installed_files,
        total_size_bytes,
        reused_install: false,
    })
}
