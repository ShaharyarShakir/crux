//! Package build system selection and dispatch.
//!
//! The shared lifecycle (`super::pipeline` and the install engine) handles
//! fingerprints, caching, metadata, dependencies and publication. Everything
//! that depends on which build system a package uses goes through
//! [`PackageBuildSystem`]. Application builds do not use this module.
//!
//! The set of build systems is closed: adding one means adding a variant to
//! both enums, and the compiler then points at every decision it has to make.

pub(crate) mod cmake;
pub(crate) mod meson;

use self::cmake::CMake;
use self::meson::Meson;
use super::fingerprint::BuildFingerprint;
use super::package_dependencies::BuildDependencies;
use super::sandbox::{FAILURE_HINT, Jail, Sandbox, check_staging, copy_source, source_copy};
use super::selection::{AmbientEnv, ToolchainSelection};
use super::toolchain::ToolchainInfo;
use super::{BuildError, BuildRequest, BuildResult};
use crate::build::metadata::{BuildConfiguration, SelectedToolchain};
use crate::install::InstallError;
use std::io;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

/// Left in a package build root when a stale build was discarded, so that an
/// installation made from it is replaced instead of reused.
pub(crate) const REINSTALL_MARKER: &str = "reinstall-required";

/// Left in a package build root: the digest of the compiler and environment
/// inputs, which the installation made from it records.
pub(crate) const ENVIRONMENT_DIGEST_FILE: &str = "environment.digest";

/// The build system a package declares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BuildSystemKind {
    Cmake,
    Meson,
}

impl BuildSystemKind {
    /// The kind for a definition's `[build] system` value. Definitions without
    /// one are CMake packages. An unknown value is `None`, never a fallback.
    pub(crate) fn from_declared(declared: Option<&str>) -> Option<Self> {
        match declared {
            None | Some("cmake") => Some(Self::Cmake),
            Some("meson") => Some(Self::Meson),
            Some(_) => None,
        }
    }
}

/// One configured build directory to compile.
pub(crate) struct BuildStep<'a> {
    pub request: &'a BuildRequest,
    pub toolchain: &'a ToolchainInfo,
    pub selection: &'a ToolchainSelection,
    pub dependencies: &'a BuildDependencies,
    pub build_dir: &'a Path,
    pub configure_log_path: &'a Path,
    pub build_log_path: &'a Path,
}

/// Exit codes of a successful configure and build.
pub(crate) struct StepExitCodes {
    pub configure: i32,
    pub build: i32,
}

/// The adapter running a package's build system.
#[derive(Clone, Copy)]
pub(crate) enum PackageBuildSystem<'a> {
    Cmake(&'a CMake),
    Meson(&'a Meson),
}

impl PackageBuildSystem<'_> {
    /// The cache identity of one package build.
    pub(crate) fn fingerprint(
        self,
        request: &BuildRequest,
        toolchain: &ToolchainInfo,
        selection: &ToolchainSelection,
        dependencies: &BuildDependencies,
    ) -> BuildFingerprint {
        match self {
            Self::Cmake(_) => {
                let mut extra = selection
                    .toolchain_file_fields(&request.source_dir, &request.configuration.extra_env);
                extra.extend(selection.target_fields(request.package_id.name().as_str()));
                let mut environment = selection.fingerprint_fields();
                if self.sandbox().is_some() {
                    environment.extend(Sandbox::fingerprint_fields());
                }
                environment.extend(
                    extra
                        .iter()
                        .map(|(label, value)| (*label, value.as_slice())),
                );
                BuildFingerprint::compute_with_inputs(
                    &request.package_id,
                    &request.source_checksum,
                    toolchain,
                    &request.configuration,
                    &environment,
                    &dependencies.fingerprint_fields(),
                )
            }
            Self::Meson(_) => {
                let mut environment = selection.fingerprint_fields();
                if self.sandbox().is_some() {
                    environment.extend(Sandbox::fingerprint_fields());
                }
                BuildFingerprint::compute_meson(
                    &request.package_id,
                    &request.source_checksum,
                    toolchain,
                    &request.configuration,
                    &selection.compiler_identity(),
                    &environment,
                    &dependencies.fingerprint_fields(),
                )
            }
        }
    }

    /// The sandbox the build steps run in, when sandboxing is on.
    pub(crate) fn sandbox(&self) -> Option<&Sandbox> {
        match self {
            Self::Cmake(cmake) => cmake.sandbox.as_deref(),
            Self::Meson(meson) => meson.sandbox.as_deref(),
        }
    }

    /// Fails when sandboxing is on and cannot be used.
    pub(crate) fn check_sandbox(&self) -> Result<(), String> {
        match self.sandbox() {
            Some(sandbox) => sandbox.ensure_available().map(|_| ()),
            None => Ok(()),
        }
    }

    /// Makes `build_root` ready for a sandboxed build from `source_dir`.
    pub(crate) fn prepare_sandbox(&self, source_dir: &Path, build_root: &Path) -> io::Result<()> {
        if self.sandbox().is_some() && cfg!(target_os = "linux") {
            copy_source(source_dir, &source_copy(build_root))?;
        }
        Ok(())
    }

    /// Fails when `source_dir` is not a project of this build system.
    pub(crate) fn check_source(self, source_dir: &Path) -> Result<(), BuildError> {
        match self {
            Self::Cmake(cmake) => cmake.check_source(source_dir),
            Self::Meson(meson) => meson.check_source(source_dir),
        }
    }

    /// Finds the build tools and resolves the compilers for `config`.
    pub(crate) fn detect(
        self,
        config: &BuildConfiguration,
        ambient: Option<&AmbientEnv>,
    ) -> Result<(ToolchainInfo, ToolchainSelection), BuildError> {
        match self {
            Self::Cmake(cmake) => cmake.detect(config, ambient),
            Self::Meson(meson) => meson.detect(config, ambient),
        }
    }

    /// Whether `build_dir` still holds a configured tree to install from.
    pub(crate) fn is_configured(self, build_dir: &Path) -> bool {
        match self {
            Self::Cmake(cmake) => cmake.is_configured(build_dir),
            Self::Meson(meson) => meson.is_configured(build_dir),
        }
    }

    /// Whether the build in `build_dir` is known to have used another compiler
    /// or other ambient flags than `selection`.
    pub(crate) fn conflicts_with(
        self,
        selection: &ToolchainSelection,
        recorded: Option<&SelectedToolchain>,
        build_dir: &Path,
        config: &BuildConfiguration,
    ) -> bool {
        match self {
            Self::Cmake(cmake) => cmake.conflicts_with(selection, recorded, build_dir, config),
            // Every input is in the fingerprint, and the tree is always reset.
            Self::Meson(_) => false,
        }
    }

    /// Whether `build_dir` cannot be reconfigured in place for `selection`.
    pub(crate) fn tree_needs_reset(self, selection: &ToolchainSelection, build_dir: &Path) -> bool {
        match self {
            Self::Cmake(cmake) => cmake.tree_needs_reset(selection, build_dir),
            Self::Meson(_) => true,
        }
    }

    /// Configures and compiles one package.
    pub(crate) fn configure_and_build(
        self,
        step: &BuildStep<'_>,
    ) -> Result<StepExitCodes, BuildError> {
        match self {
            Self::Cmake(cmake) => cmake.configure_and_build(step),
            Self::Meson(meson) => meson.configure_and_build(step),
        }
    }

    /// Whether a build tree entry is bookkeeping rather than a possible artifact.
    pub(crate) fn is_build_internal(self, file_name: &str) -> bool {
        match self {
            Self::Cmake(cmake) => cmake.is_build_internal(file_name),
            Self::Meson(meson) => meson.is_build_internal(file_name),
        }
    }

    /// Fails when `build_dir` has nothing the install step could use.
    pub(crate) fn check_installable(self, build_dir: &Path) -> Result<(), InstallError> {
        match self {
            Self::Cmake(cmake) => cmake.check_installable(build_dir),
            Self::Meson(meson) => meson.check_installable(build_dir),
        }
    }

    /// Installs `build` into the empty `staging_dir`, laid out as a prefix.
    pub(crate) fn install_into(
        self,
        build: &BuildResult,
        staging_dir: &Path,
        dependencies: &BuildDependencies,
    ) -> Result<(), InstallError> {
        let jail = match self.sandbox() {
            Some(sandbox) => Some(install_jail(sandbox, build, staging_dir, dependencies)?),
            None => None,
        };
        match self {
            Self::Cmake(cmake) => cmake.install_into(build, staging_dir, jail),
            Self::Meson(meson) => meson.install_into(build, staging_dir, jail),
        }?;
        // What promotion moved must still stay inside.
        if self.sandbox().is_some() {
            check_staging(staging_dir).map_err(InstallError::SecurityViolation)?;
        }
        Ok(())
    }
}

/// The confinement of one package's install step.
fn install_jail(
    sandbox: &Sandbox,
    build: &BuildResult,
    staging_dir: &Path,
    dependencies: &BuildDependencies,
) -> Result<Jail, InstallError> {
    let fail = InstallError::SandboxUnavailable;
    let mut jail = Jail::new(sandbox, &build.source_dir, &build.build_dir).map_err(fail)?;
    // The compilers the build recorded: install rules may run them or the
    // tools beside them.
    let recorded = std::fs::read_to_string(&build.metadata_path)
        .ok()
        .and_then(|text| toml::from_str::<crate::build::BuildMetadata>(&text).ok())
        .and_then(|metadata| metadata.selected_toolchain);
    if let Some(recorded) = recorded {
        for compiler in [recorded.c_compiler, recorded.cxx_compiler]
            .into_iter()
            .flatten()
        {
            jail.policy.tool(&compiler.path);
        }
    }
    for prefix in dependencies.prefixes() {
        jail.policy.read_only(prefix);
    }
    jail.policy
        .writable(staging_dir, staging_dir)
        .map_err(InstallError::SecurityViolation)?;
    Ok(jail)
}

/// `command` as it is to be run: confined, when `jail` is set.
fn confine(jail: Option<&Jail>, command: Command) -> io::Result<Command> {
    match jail {
        Some(jail) => jail.wrap(&command).map_err(io::Error::other),
        None => Ok(command),
    }
}

/// `summary`, saying that the step was confined when it was.
fn with_hint(summary: String, jail: Option<&Jail>) -> String {
    match jail {
        Some(_) => format!("{summary}\n\n{FAILURE_HINT}"),
        None => summary,
    }
}

/// Runs one build step, streaming its complete output into `log_path`
/// (and to the request's live observer) while keeping only a bounded
/// tail in memory. Package builds have no time limit, as before.
fn run_step(
    command: &mut Command,
    log_path: &Path,
    display: &str,
    request: &BuildRequest,
) -> Result<crate::core::process::ProcessOutput, io::Error> {
    crate::core::process::run_logged(
        command,
        Duration::ZERO,
        crate::core::process::LoggedRun {
            log_path,
            header: format!("$ {display}\n\n"),
            tail_limit: crate::core::process::DEFAULT_TAIL_LIMIT,
            tee: request.output_observer.as_ref().map(|o| o.0.clone()),
        },
    )
}

/// The text summarized on failure: stderr when it has content, else stdout.
fn failure_text(output: &crate::core::process::ProcessOutput) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    if stderr.trim().is_empty() {
        String::from_utf8_lossy(&output.stdout).into_owned()
    } else {
        stderr.into_owned()
    }
}

fn extract_log_tail(log: &str, max_lines: usize) -> String {
    let lines: Vec<&str> = log.lines().collect();
    if lines.len() <= max_lines {
        log.to_string()
    } else {
        let tail = &lines[lines.len() - max_lines..];
        format!("[...]\n{}", tail.join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_known_declarations_select_a_build_system() {
        for declared in [None, Some("cmake")] {
            assert_eq!(
                BuildSystemKind::from_declared(declared),
                Some(BuildSystemKind::Cmake)
            );
        }
        assert_eq!(
            BuildSystemKind::from_declared(Some("meson")),
            Some(BuildSystemKind::Meson)
        );
        for declared in ["autotools", "custom", "catalog-only", "CMake", "Meson", ""] {
            assert_eq!(BuildSystemKind::from_declared(Some(declared)), None);
        }
    }
}
