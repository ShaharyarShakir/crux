//! Implementation of the `crux integrate cmake` command.

use crate::build::BuildProfile;
use crate::cli::CliError;
use crate::cli::commands::target::declared_target;
use crate::cli::commands::warn_if_not_recorded;
use crate::cli::load_active_catalog;
use crate::cli::workspace::layout_of;
use crate::integrate::validation::validate_installation_in;
use crate::integrate::{
    CMakeIntegrationGenerator, IntegrationError, collect_transitive_dependencies,
};
use crate::package::PackageName;
use crate::project::manifest::MANIFEST_FILENAME;
use crate::resolution::lockfile::{
    LOCKFILE_FILENAME, LockError, LockedPackage, Lockfile, check_lockfile_sync,
};
use std::io::Write;
use std::path::Path;

pub fn run_integrate_cmake<W: Write, E: Write>(
    project_dir: &Path,
    package_spec: Option<&str>,
    profile: BuildProfile,
    output: Option<&Path>,
    locked: bool,
    stdout: &mut W,
    stderr: &mut E,
) -> Result<(), CliError> {
    run_integrate_cmake_for(
        project_dir,
        package_spec,
        profile,
        output,
        locked,
        None,
        stdout,
        stderr,
    )
}

/// [`run_integrate_cmake`] for the manifest target `target`, when one is named.
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_integrate_cmake_for<W: Write, E: Write>(
    project_dir: &Path,
    package_spec: Option<&str>,
    profile: BuildProfile,
    output: Option<&Path>,
    locked: bool,
    target: Option<&str>,
    stdout: &mut W,
    stderr: &mut E,
) -> Result<(), CliError> {
    // Only the name matters here: no compiler is run.
    if let Some(name) = target {
        declared_target(project_dir, name, stderr)?;
    }
    // In a workspace the lockfile and installations are the root's.
    let layout = layout_of(project_dir, stderr)?;
    let root = layout.root.as_path();
    let state_root = layout.deps_state_dir(target);
    let manifest_path = root.join(MANIFEST_FILENAME);
    let lockfile_path = root.join(LOCKFILE_FILENAME);

    if !manifest_path.is_file() {
        let err = CliError::General(format!(
            "manifest not found at '{}'. Run 'crux init' to initialize a project.",
            manifest_path.display()
        ));
        writeln!(stderr, "{err}")?;
        return Err(err);
    }

    if !lockfile_path.is_file() {
        let err = CliError::Integration(Box::new(IntegrationError::LockfileMissing(
            lockfile_path.clone(),
        )));
        writeln!(stderr, "{err}")?;
        return Err(err);
    }

    let lockfile = match Lockfile::load_from_path(&lockfile_path) {
        Ok(lf) => lf,
        Err(e) => {
            let err = CliError::Lock(LockError::Lockfile(e));
            writeln!(stderr, "{err}")?;
            return Err(err);
        }
    };

    if locked {
        let (catalog, _) = load_active_catalog(root, stderr)?;
        if let Err(err) = check_lockfile_sync(root, &catalog) {
            let cli_err = CliError::Integration(Box::new(IntegrationError::LockfileOutOfSync(
                err.to_string(),
            )));
            writeln!(stderr, "{cli_err}")?;
            return Err(cli_err);
        }
    }

    // Determine target packages to integrate
    let target_packages: Vec<LockedPackage> = if let Some(spec) = package_spec {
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

        let matched_name = if lockfile.packages.iter().any(|p| p.name == raw_pkg_name) {
            raw_pkg_name
        } else if let Some(m) = lockfile
            .packages
            .iter()
            .find(|p| p.name.as_str().eq_ignore_ascii_case(raw_pkg_name.as_str()))
        {
            m.name.clone()
        } else {
            let err = CliError::Integration(Box::new(IntegrationError::PackageNotFoundInLockfile(
                name_str.to_string(),
            )));
            writeln!(stderr, "{err}")?;
            return Err(err);
        };

        if let Some(expected_ver) = ver_req {
            let parsed_ver = semver::Version::parse(expected_ver).map_err(|e| {
                let err = CliError::General(format!("invalid version '{expected_ver}': {e}"));
                writeln!(stderr, "{err}").ok();
                err
            })?;
            let locked_pkg = lockfile
                .packages
                .iter()
                .find(|p| p.name == matched_name)
                .unwrap();
            if locked_pkg.version != parsed_ver {
                let err = CliError::General(format!(
                    "package '{name_str}' is locked at version {} in crux.lock, but requested {}",
                    locked_pkg.version, parsed_ver
                ));
                writeln!(stderr, "{err}")?;
                return Err(err);
            }
        }

        collect_transitive_dependencies(&lockfile, matched_name.as_str())
            .map_err(|e| CliError::Integration(Box::new(e)))?
    } else {
        // A nested member has its own file, holding what it depends on.
        let mut pkgs = match layout.nested_member() {
            Some(_) => layout.scoped(&lockfile).packages,
            None => lockfile.packages.clone(),
        };
        pkgs.sort_by(|a, b| a.name.cmp(&b.name));
        pkgs
    };

    let mut validated = Vec::new();
    for pkg in &target_packages {
        match validate_installation_in(
            &state_root,
            pkg.name.as_str(),
            &pkg.version.to_string(),
            profile,
        ) {
            Ok(v) => {
                warn_if_not_recorded(stderr, &v)?;
                validated.push(v);
            }
            Err(e) => {
                let cli_err = CliError::Integration(Box::new(e));
                writeln!(stderr, "{cli_err}")?;
                return Err(cli_err);
            }
        }
    }

    let mut generator = CMakeIntegrationGenerator::new(root).with_profile(profile);
    if let Some(name) = target {
        generator = generator.with_target(name);
    }
    if layout.nested_member().is_some() {
        generator = generator
            .with_state(layout.deps_state(target))
            .with_output_path(
                layout
                    .app_state_dir(target)
                    .join("cmake")
                    .join("CruxDependencies.cmake"),
            );
    }
    if let Some(path) = output {
        generator = generator.with_output_path(path);
    }
    let result = generator
        .integrate_packages(&validated)
        .map_err(|e| CliError::Integration(Box::new(e)))?;

    if validated.is_empty() {
        writeln!(stdout, "Integrated 0 packages into CMake configuration.")?;
    } else if validated.len() == 1 {
        writeln!(stdout, "Integrated 1 package into CMake configuration:")?;
        let p = &validated[0];
        let rel_dir = p.install_dir.strip_prefix(root).unwrap_or(&p.install_dir);
        writeln!(
            stdout,
            "  - {} {} ({})",
            p.package_id.name(),
            p.package_id.version(),
            rel_dir.display()
        )?;
    } else {
        writeln!(
            stdout,
            "Integrated {} packages into CMake configuration:",
            validated.len()
        )?;
        for p in &validated {
            let rel_dir = p.install_dir.strip_prefix(root).unwrap_or(&p.install_dir);
            writeln!(
                stdout,
                "  - {} {} ({})",
                p.package_id.name(),
                p.package_id.version(),
                rel_dir.display()
            )?;
        }
    }

    writeln!(stdout, "\nGenerated: {}", result.output_path.display())?;
    let include_path = result
        .output_path
        .strip_prefix(project_dir)
        .or_else(|_| result.output_path.strip_prefix(root))
        .unwrap_or(&result.output_path);
    if include_path.is_absolute() {
        writeln!(
            stdout,
            "\nTo use in your CMakeLists.txt:\n    include(\"{}\")",
            include_path.display()
        )?;
    } else {
        writeln!(
            stdout,
            "\nTo use in your CMakeLists.txt:\n    include(\"${{CMAKE_CURRENT_SOURCE_DIR}}/{}\")",
            include_path.display()
        )?;
    }

    Ok(())
}
