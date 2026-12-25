//! Implementation of the `crux install` command.

use crate::binary_cache::publish::Built;
use crate::binary_cache::restore::Candidate;
use crate::binary_cache::session::Session;
use crate::build::package_dependencies::BuildDependencies;
use crate::build::{BuildProfile, BuildRequest, CMakeBuildEngine};
use crate::cli::CliError;
use crate::cli::commands::build::sort_packages_topologically;
use crate::cli::commands::target::{SelectedTarget, check_package_overrides, select_target};
use crate::cli::commands::{
    DefinitionClosure, build_configuration_for, dependency_failure, missing_definition_error,
    require_supported_build_system, warn_legacy_locked_checksum,
};
use crate::cli::load_active_catalog;
use crate::cli::report::AcquisitionReporter;
use crate::cli::workspace::layout_of;
use crate::install::{CMakeInstallEngine, InstallRequest, InstallResult};
use crate::package::{PackageId, PackageName};
use crate::project::manifest::MANIFEST_FILENAME;
use crate::registry::PackageSourceDefinition;
use crate::registry::load_config;
use crate::resolution::catalog::PackageCatalog;
use crate::resolution::lockfile::{
    LOCKFILE_FILENAME, LockError, LockedPackage, Lockfile, check_lockfile_sync,
};
use crate::resolution::{DirectSource, PackageSource};
use crate::source::{AcquisitionError, ActiveCatalog, SourceAcquirer, SourceCache};
use std::collections::BTreeSet;
use std::fs;
use std::io::Write;
use std::path::Path;

pub fn run_install<W1: Write, W2: Write>(
    project_dir: &Path,
    package_spec: Option<&str>,
    profile: BuildProfile,
    force: bool,
    locked: bool,
    stdout: W1,
    stderr: W2,
) -> Result<(), CliError> {
    run_install_selected(
        project_dir,
        package_spec,
        profile,
        force,
        locked,
        None,
        &None,
        stdout,
        stderr,
    )
}

/// [`run_install`] for the manifest target `target`, when one is named.
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_install_for<W1: Write, W2: Write>(
    project_dir: &Path,
    package_spec: Option<&str>,
    profile: BuildProfile,
    force: bool,
    locked: bool,
    target: Option<&str>,
    stdout: W1,
    mut stderr: W2,
) -> Result<(), CliError> {
    let target = select_target(project_dir, target, &mut stderr)?;
    run_install_selected(
        project_dir,
        package_spec,
        profile,
        force,
        locked,
        None,
        &target,
        stdout,
        stderr,
    )
}

/// What installing one package requested by name or needed by one requires.
pub(crate) struct PackageInstaller<'a> {
    pub project_dir: &'a Path,
    /// Where installations live: `.crux`, or a target's own directory.
    pub state_dir: &'a Path,
    pub catalog: &'a ActiveCatalog,
    pub acquirer: &'a SourceAcquirer,
    pub reporter: &'a AcquisitionReporter,
    pub build_engine: &'a CMakeBuildEngine,
    pub install_engine: &'a CMakeInstallEngine,
    pub profile: BuildProfile,
    pub binary_cache: &'a Session,
}

impl PackageInstaller<'_> {
    /// Builds and installs `id`, whose dependencies in `closure` must already
    /// be installed. With `locked`, the source is verified against that
    /// lockfile entry. `force` replaces an existing installation.
    pub(crate) fn install<W: Write>(
        &self,
        id: &PackageId,
        closure: &DefinitionClosure,
        locked: Option<&LockedPackage>,
        force: bool,
        stderr: &mut W,
    ) -> Result<InstallResult, CliError> {
        let def = self.catalog.definition(id).ok_or_else(|| {
            let err = missing_definition_error(self.catalog, id);
            writeln!(stderr, "{err}").ok();
            err
        })?;

        let build_system = require_supported_build_system(def, id, stderr)?;

        let dependencies =
            BuildDependencies::resolve(self.state_dir, &closure.dependencies_of(id)?, self.profile)
                .map_err(|err| dependency_failure(stderr, err, id))?;

        let acquired = match locked {
            Some(locked) => self
                .catalog
                .acquire_locked_with_status(self.acquirer, self.project_dir, locked, false)
                .map(|(acquired, status)| (acquired, Some(status))),
            None => self
                .catalog
                .acquire_definition(self.acquirer, self.project_dir, id, false)
                .map(|acquired| (acquired, None)),
        };
        self.reporter.flush_into(stderr)?;
        let (acquired, status) = acquired.map_err(|e| {
            writeln!(stderr, "error: failed to acquire package '{id}': {e}").ok();
            CliError::Acquisition(Box::new(e))
        })?;
        if let Some(status) = status {
            warn_legacy_locked_checksum(stderr, id, status, &mut BTreeSet::new())?;
        }

        let source_checksum = acquired.checksum.clone();
        let build_req = BuildRequest::new(id.clone(), acquired.source_dir, acquired.checksum)
            .with_configuration(build_configuration_for(def, self.profile))
            .with_force(self.binary_cache.rebuild_for_record(force));

        let local_source = is_local_source(self.catalog, id);
        let candidate = Candidate {
            build_engine: self.build_engine,
            install_engine: self.install_engine,
            kind: build_system,
            request: &build_req,
            dependencies: &dependencies,
            local_source,
            force,
        };
        if let Some(installed) = self.binary_cache.restore(&candidate, stderr)? {
            return Ok(installed);
        }

        let build_result = crate::cli::report::build_package_with_dependencies(
            self.build_engine,
            build_system,
            build_req.clone(),
            &dependencies,
            stderr,
        )?;
        self.binary_cache.record_build(
            Built {
                project_dir: self.project_dir,
                build_engine: self.build_engine,
                kind: build_system,
                request: &build_req,
                dependencies: &dependencies,
                local_source,
            },
            &build_result,
            stderr,
        );
        crate::ui::status(
            stderr,
            "Installing",
            &crate::cli::report::package_label(&build_result.package_id),
        )?;

        let install_req = InstallRequest::new(build_result)
            .with_source_checksum(source_checksum)
            .with_force(force);
        let installed = self
            .install_engine
            .install_with_dependencies(build_system, &install_req, &dependencies)
            .map_err(|e| {
                writeln!(stderr, "{e}").ok();
                CliError::Install(Box::new(e))
            })?;
        self.binary_cache
            .record_install(&install_req.build_result, &installed, stderr);
        Ok(installed)
    }
}

/// Whether the source of `id` is a local directory.
pub(crate) fn is_local_source(catalog: &ActiveCatalog, id: &PackageId) -> bool {
    matches!(
        catalog.source_for(id).and_then(PackageSource::direct),
        Some(DirectSource::Path { .. })
    ) || catalog
        .definition(id)
        .is_some_and(|definition| matches!(definition.source, PackageSourceDefinition::Path { .. }))
}

/// The one-line report for a package installed as a prerequisite.
pub(crate) fn write_prerequisite<W: Write>(
    stdout: &mut W,
    id: &PackageId,
    result: &InstallResult,
    binary_cache: &Session,
) -> Result<(), CliError> {
    let origin = binary_cache.origin_note(result);
    if result.reused_install {
        writeln!(stdout, "  [cached]    {id}{origin}")?;
    } else {
        writeln!(
            stdout,
            "  [installed] {id} ({} files, {} bytes){origin}",
            result.installed_files.len(),
            result.total_size_bytes
        )?;
    }
    Ok(())
}

/// [`run_install`], optionally restricted to the locked packages named in
/// `only` (lockfile installs only).
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_install_selected<W1: Write, W2: Write>(
    project_dir: &Path,
    package_spec: Option<&str>,
    profile: BuildProfile,
    force: bool,
    locked: bool,
    only: Option<&BTreeSet<PackageName>>,
    target: &SelectedTarget,
    mut stdout: W1,
    mut stderr: W2,
) -> Result<(), CliError> {
    // In a workspace the lockfile, `.crux` and locked paths are the root's.
    let layout = layout_of(project_dir, &mut stderr)?;
    let root = layout.root.as_path();
    let lockfile_path = root.join(LOCKFILE_FILENAME);

    // If --locked was specified, verify lockfile presence immediately
    if locked && !lockfile_path.is_file() {
        let err = CliError::General(format!(
            "--locked was specified, but lockfile not found at '{}': run 'crux lock' first",
            lockfile_path.display()
        ));
        writeln!(stderr, "{err}")?;
        return Err(err);
    }

    let (catalog, _catalog_note) = match load_active_catalog(root, &mut stderr) {
        Ok(pair) => pair,
        Err(err) => {
            writeln!(stderr, "{err}")?;
            return Err(err);
        }
    };
    let reg_name = catalog.registry_name().to_string();

    // If --locked was specified, validate synchronization with crux.toml if manifest exists
    if locked {
        let manifest_path = root.join(MANIFEST_FILENAME);
        if manifest_path.is_file()
            && let Err(err) = check_lockfile_sync(root, &catalog)
        {
            let cli_err = CliError::Lock(err);
            writeln!(stderr, "{cli_err}")?;
            return Err(cli_err);
        }
    }

    let state_root = layout.deps_state_dir(target.as_ref().map(|t| t.config.name.as_str()));
    let builds_root = state_root.join("builds");
    let install_root = state_root.join("installed");
    let staging_root = state_root.join("staging");

    let config = match load_config(Some(root)) {
        Ok(cfg) => cfg,
        Err(err) => {
            let cli_err = CliError::Registry(Box::new(err));
            writeln!(stderr, "{cli_err}").ok();
            return Err(cli_err);
        }
    };
    let cache = SourceCache::from_config(&config).map_err(AcquisitionError::Io)?;
    let reporter = crate::cli::report::AcquisitionReporter::new();
    let acquirer = SourceAcquirer::new(cache).with_observer(reporter.clone());
    let binary_cache = Session::load(root, &mut stderr)?;

    let sandbox = crate::cli::sandbox::resolve(root, &mut stderr)?;
    let build_engine = CMakeBuildEngine::new(&builds_root)
        .with_target(target.clone())
        .with_sandbox(sandbox.clone());
    let install_engine =
        CMakeInstallEngine::new(&install_root, &staging_root).with_sandbox(sandbox);

    if let Some(spec) = package_spec {
        let (name_str, ver_req) = if let Some((n, v)) = spec.split_once('@') {
            (n, Some(v))
        } else {
            (spec, None)
        };

        let raw_pkg_name = PackageName::new(name_str).map_err(|e| {
            let err = CliError::General(format!("invalid package name '{name_str}': {e}"));
            writeln!(stderr, "{err}").ok();
            err
        })?;

        let pkg_name = catalog.resolve_name(&raw_pkg_name);

        // If locked, check if package exists in lockfile
        let existing_lockfile = if lockfile_path.is_file() {
            fs::read_to_string(&lockfile_path)
                .ok()
                .and_then(|c| Lockfile::from_toml_str(&c).ok())
        } else {
            None
        };

        if locked {
            if let Some(ref lf) = existing_lockfile {
                if !lf.packages.iter().any(|p| p.name == pkg_name) {
                    let err = CliError::General(format!(
                        "--locked was specified, but package '{pkg_name}' is not in crux.lock"
                    ));
                    writeln!(stderr, "{err}")?;
                    return Err(err);
                }
            } else {
                let err = CliError::General(format!(
                    "--locked was specified, but lockfile not found at '{}'",
                    lockfile_path.display()
                ));
                writeln!(stderr, "{err}")?;
                return Err(err);
            }
        }

        let target_id = if let Some(ver_str) = ver_req {
            let version = semver::Version::parse(ver_str).map_err(|e| {
                let err = CliError::General(format!("invalid version '{ver_str}': {e}"));
                writeln!(stderr, "{err}").ok();
                err
            })?;
            PackageId::new(pkg_name.clone(), version)
        } else if let Some(ref lf) = existing_lockfile
            && let Some(locked_pkg) = lf.packages.iter().find(|p| p.name == pkg_name)
        {
            PackageId::new(pkg_name.clone(), locked_pkg.version.clone())
        } else {
            let entries = catalog
                .get_package_versions(&pkg_name)
                .map_err(|e| CliError::General(format!("error querying package versions: {e}")))?;
            if entries.is_empty() {
                let err = CliError::General(format!(
                    "package '{pkg_name}' not found in registry '{reg_name}'"
                ));
                writeln!(stderr, "{err}")?;
                return Err(err);
            }
            let highest = entries.last().unwrap().version.clone();
            PackageId::new(pkg_name.clone(), highest)
        };

        let closure = DefinitionClosure::collect(&target_id, &catalog, existing_lockfile.as_ref())?;
        let packages_to_install = &closure.order;

        // If multiple packages, print overview
        if packages_to_install.len() > 1 {
            writeln!(
                stdout,
                "Installing {target_id} and {} dependencies [{profile}]...",
                packages_to_install.len() - 1
            )?;
        } else {
            writeln!(stdout, "Installing {target_id} [{profile}]...")?;
        }

        let installer = PackageInstaller {
            project_dir: root,
            state_dir: &state_root,
            catalog: &catalog,
            acquirer: &acquirer,
            reporter: &reporter,
            build_engine: &build_engine,
            install_engine: &install_engine,
            profile,
            binary_cache: &binary_cache,
        };
        for pkg in packages_to_install {
            let is_target = pkg == &target_id;
            let pkg_force = if is_target { force } else { false };
            let install_result = installer.install(pkg, &closure, None, pkg_force, &mut stderr)?;

            if is_target {
                let status_str = if install_result.reused_install {
                    "reused cached installation"
                } else {
                    "installed successfully"
                };
                writeln!(stdout, "\nSuccessfully installed {pkg} ({status_str}):")?;
                let origin = binary_cache.origin_note(&install_result);
                if !origin.is_empty() {
                    let origin = origin.trim_matches([' ', '[', ']']);
                    writeln!(stdout, "  Origin:       {origin}")?;
                }
                writeln!(stdout, "  Profile:      {}", profile)?;
                writeln!(stdout, "  Fingerprint:  {}", install_result.fingerprint)?;
                writeln!(
                    stdout,
                    "  Install Dir:  {}",
                    install_result.install_dir.display()
                )?;
                writeln!(
                    stdout,
                    "  Metadata:     {}",
                    install_result.metadata_path.display()
                )?;
                writeln!(
                    stdout,
                    "  Total Size:   {} bytes",
                    install_result.total_size_bytes
                )?;
                writeln!(
                    stdout,
                    "  Files ({}):",
                    install_result.installed_files.len()
                )?;
                for file in &install_result.installed_files {
                    writeln!(
                        stdout,
                        "    - {} ({}, {} bytes)",
                        file.relative_path.display(),
                        file.file_type,
                        file.size_bytes
                    )?;
                }
            } else {
                write_prerequisite(&mut stdout, pkg, &install_result, &binary_cache)?;
            }
        }

        Ok(())
    } else {
        // Install dependencies from lockfile
        if !lockfile_path.is_file() {
            let err = CliError::General(format!(
                "lockfile not found at '{}': run 'crux lock' first to generate it",
                lockfile_path.display()
            ));
            writeln!(stderr, "{err}")?;
            return Err(err);
        }

        let lock_content = fs::read_to_string(&lockfile_path).map_err(|e| {
            let err = CliError::General(format!(
                "failed to read lockfile '{}': {e}",
                lockfile_path.display()
            ));
            writeln!(stderr, "{err}").ok();
            err
        })?;
        let lockfile = Lockfile::from_toml_str(&lock_content).map_err(|e| {
            let err = CliError::Lock(LockError::Lockfile(e));
            writeln!(stderr, "{err}").ok();
            err
        })?;

        check_package_overrides(target, &layout.scoped(&lockfile), &mut stderr)?;
        if lockfile.packages.is_empty() {
            writeln!(stdout, "No dependencies to install in lockfile.")?;
            return Ok(());
        }

        let mut ordered_packages = sort_packages_topologically(&lockfile.packages);
        if let Some(names) = only.cloned().or_else(|| layout.member_packages(&lockfile)) {
            ordered_packages.retain(|pkg| names.contains(&pkg.name));
        }
        writeln!(
            stdout,
            "Installing {} project dependencies [{profile}]...",
            ordered_packages.len()
        )?;
        let mut legacy_warned = std::collections::BTreeSet::new();
        let mut installed_count = 0;
        let mut cached_count = 0;
        let mut binary_count = 0;

        for locked_pkg in &ordered_packages {
            let id = PackageId::new(locked_pkg.name.clone(), locked_pkg.version.clone());
            let def = catalog.definition(&id).ok_or_else(|| {
                let err = missing_definition_error(&catalog, &id);
                writeln!(stderr, "{err}").ok();
                err
            })?;

            let build_system = require_supported_build_system(def, &id, &mut stderr)?;

            // Installed earlier in this loop, or already current on disk.
            let dependencies =
                BuildDependencies::for_locked(&state_root, &lockfile.packages, locked_pkg, profile)
                    .map_err(|err| dependency_failure(&mut stderr, err, &id))?;

            let acquired = catalog.acquire_locked_with_status(&acquirer, root, locked_pkg, false);
            reporter.flush_into(&mut stderr)?;
            let (acquired, status) = acquired.map_err(|e| {
                writeln!(stderr, "error: failed to acquire package '{id}': {e}").ok();
                CliError::Acquisition(Box::new(e))
            })?;
            warn_legacy_locked_checksum(&mut stderr, &id, status, &mut legacy_warned)?;

            let build_config = build_configuration_for(def, profile);
            let source_checksum = acquired.checksum.clone();
            let build_req = BuildRequest::new(id.clone(), acquired.source_dir, acquired.checksum)
                .with_configuration(build_config)
                .with_force(binary_cache.rebuild_for_record(force));

            let local_source = is_local_source(&catalog, &id);
            let candidate = Candidate {
                build_engine: &build_engine,
                install_engine: &install_engine,
                kind: build_system,
                request: &build_req,
                dependencies: &dependencies,
                local_source,
                force,
            };
            if let Some(restored) = binary_cache.restore(&candidate, &mut stderr)? {
                binary_count += 1;
                writeln!(
                    stdout,
                    "  [binary]    {id} ({} files){}",
                    restored.installed_files.len(),
                    binary_cache.origin_note(&restored)
                )?;
                continue;
            }

            let build_result = crate::cli::report::build_package_with_dependencies(
                &build_engine,
                build_system,
                build_req.clone(),
                &dependencies,
                &mut stderr,
            )?;
            binary_cache.record_build(
                Built {
                    project_dir: root,
                    build_engine: &build_engine,
                    kind: build_system,
                    request: &build_req,
                    dependencies: &dependencies,
                    local_source,
                },
                &build_result,
                &mut stderr,
            );
            crate::ui::status(
                &mut stderr,
                "Installing",
                &crate::cli::report::package_label(&build_result.package_id),
            )?;

            let install_req = InstallRequest::new(build_result)
                .with_source_checksum(source_checksum)
                .with_force(force);
            let install_result = install_engine
                .install_with_dependencies(build_system, &install_req, &dependencies)
                .map_err(|e| {
                    writeln!(stderr, "{e}").ok();
                    CliError::Install(Box::new(e))
                })?;
            binary_cache.record_install(&install_req.build_result, &install_result, &mut stderr);

            let origin = binary_cache.origin_note(&install_result);
            if install_result.reused_install {
                cached_count += 1;
                writeln!(
                    stdout,
                    "  [cached]    {} (inventory: {} files){origin}",
                    id,
                    install_result.installed_files.len()
                )?;
            } else {
                installed_count += 1;
                writeln!(
                    stdout,
                    "  [installed] {} ({} files, {} bytes){origin}",
                    id,
                    install_result.installed_files.len(),
                    install_result.total_size_bytes
                )?;
            }
        }

        writeln!(
            stdout,
            "\nInstallation completed: {installed_count} installed, {cached_count} reused from cache."
        )?;
        if binary_cache.enabled() {
            writeln!(stdout, "Binary cache: {binary_count} installed or reused.")?;
        }
        Ok(())
    }
}
