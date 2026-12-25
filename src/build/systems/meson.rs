//! The Meson adapter for package builds, using Meson's Ninja backend: tool
//! discovery, setup, compile and install commands.
//!
//! Application projects are always built with CMake, by [`crate::build::app`].

use super::{
    BuildStep, StepExitCodes, confine, extract_log_tail, failure_text, run_step, with_hint,
};
use crate::build::metadata::{BuildConfiguration, BuildProfile, SelectedCompiler};
use crate::build::sandbox::{Jail, Sandbox, check_staging};
use crate::build::selection::{AmbientEnv, CompilerDeclarations, ToolchainSelection};
use crate::build::target::TargetToolchain;
use crate::build::toolchain::ToolchainInfo;
use crate::build::{BuildError, BuildResult};
use crate::install::{InstallError, promote_unwrapped_prefix};
use crate::registry::metadata::validate_meson_arg;
use std::ffi::OsString;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

/// Oldest releases the adapter has been exercised with.
const MINIMUM_MESON: (u32, u32) = (1, 10);
const MINIMUM_NINJA: (u32, u32) = (1, 13);

/// Variables that would change what Meson builds or where it installs, and
/// that the fingerprint does not describe.
const REMOVED_VARIABLES: [&str; 3] = ["CPPFLAGS", "DESTDIR", "NINJA"];

fn validate_meson_args(args: &[String]) -> Result<(), BuildError> {
    for arg in args {
        validate_meson_arg(arg).map_err(BuildError::InvalidConfiguration)?;
    }
    Ok(())
}

/// The Meson executable and the compiler overrides given to an engine.
#[derive(Debug, Clone)]
pub(crate) struct Meson {
    pub bin: PathBuf,
    pub c_compiler: Option<PathBuf>,
    pub cxx_compiler: Option<PathBuf>,
    /// Set when building for a `[target.<name>]`, which is not supported yet.
    pub target: Option<Arc<TargetToolchain>>,
    /// Set when sandboxing is on.
    pub sandbox: Option<Arc<Sandbox>>,
}

impl Default for Meson {
    fn default() -> Self {
        Self {
            bin: PathBuf::from("meson"),
            c_compiler: None,
            cxx_compiler: None,
            target: None,
            sandbox: None,
        }
    }
}

impl Meson {
    pub(super) fn check_source(&self, source_dir: &Path) -> Result<(), BuildError> {
        if source_dir.join("meson.build").is_file() {
            Ok(())
        } else {
            Err(BuildError::MissingMesonBuild(source_dir.to_path_buf()))
        }
    }

    /// The Meson and Ninja versions are reported in [`ToolchainInfo`] as
    /// `cmake_version` and `generator`, whose names predate Meson support.
    pub(super) fn detect(
        &self,
        config: &BuildConfiguration,
        ambient: Option<&AmbientEnv>,
    ) -> Result<(ToolchainInfo, ToolchainSelection), BuildError> {
        if let Some(target) = &self.target {
            return Err(BuildError::InvalidConfiguration(format!(
                "Meson packages cannot be built for a named target yet (target '{}'); only CMake \
                 packages can",
                target.config.name
            )));
        }
        if !config.cmake_args.is_empty() {
            return Err(BuildError::InvalidConfiguration(
                "'cmake_args' cannot be used with the Meson build system".to_string(),
            ));
        }
        validate_meson_args(&config.meson_args)?;
        let meson = tool_version("Meson", &self.bin, MINIMUM_MESON)?;
        let ninja = tool_version("Ninja", Path::new("ninja"), MINIMUM_NINJA)?;
        let selection = ToolchainSelection::resolve(
            config,
            self.c_compiler.as_deref(),
            self.cxx_compiler.as_deref(),
            ambient,
            &CompilerDeclarations {
                c: None,
                cxx: None,
                toolchain_file_variable: None,
                declared_toolchain_file: None,
            },
        )?;
        let toolchain = ToolchainInfo {
            build_system: Some("meson".to_string()),
            build_tool_version: Some(format!("meson {meson}")),
            backend: Some(format!("ninja {ninja}")),
            cmake_version: format!("meson {meson}"),
            c_compiler_version: selection.c.version.clone(),
            cxx_compiler_version: selection.cxx.version.clone(),
            generator: format!("ninja {ninja}"),
        };
        Ok((toolchain, selection))
    }

    pub(super) fn is_configured(&self, build_dir: &Path) -> bool {
        build_dir.join("meson-private/coredata.dat").is_file()
    }

    pub(super) fn configure_and_build(
        &self,
        step: &BuildStep<'_>,
    ) -> Result<StepExitCodes, BuildError> {
        let request = step.request;
        let config = &request.configuration;
        let jail = match &self.sandbox {
            Some(sandbox) => {
                let mut jail = Jail::new(sandbox, &request.source_dir, step.build_dir)
                    .map_err(BuildError::SandboxUnavailable)?;
                jail.policy.tool(&self.bin);
                step.selection
                    .expose(&mut jail.policy, &request.source_dir, false);
                for prefix in step.dependencies.prefixes() {
                    jail.policy.read_only(prefix);
                }
                Some(jail)
            }
            None => None,
        };
        let jail = jail.as_ref();

        let mut setup = Command::new(&self.bin);
        setup
            .arg("setup")
            .arg(step.build_dir)
            .arg(&request.source_dir)
            .arg("--backend=ninja")
            .arg(match config.profile {
                BuildProfile::Debug => "--buildtype=debug",
                BuildProfile::Release => "--buildtype=release",
            })
            // Meson's own defaults are `lib64` on some hosts and shared
            // libraries; packages must lay out the same way everywhere.
            .arg("--prefix=/usr/local")
            .arg("--libdir=lib")
            .arg(if config.build_shared_libs == Some(true) {
                "--default-library=shared"
            } else {
                "--default-library=static"
            })
            .arg("--wrap-mode=nodownload")
            .arg("-Dpkgconfig.relocatable=true");
        // Package options come last and keep their declared order. Managed
        // options were rejected in `detect`, so they cannot override Crux.
        for arg in &config.meson_args {
            setup.arg(arg);
        }
        let setup_code = self.run(setup, "setup", step.configure_log_path, step, jail)?;

        let mut compile = Command::new(&self.bin);
        compile.arg("compile").arg("-C").arg(step.build_dir);
        if let Some(jobs) = config.jobs {
            compile.arg("-j").arg(jobs.to_string());
        }
        let compile_code = self.run(compile, "compilation", step.build_log_path, step, jail)?;

        Ok(StepExitCodes {
            configure: setup_code,
            build: compile_code,
        })
    }

    /// Runs one Meson command with the fingerprinted environment. Compile may
    /// re-run setup, so both steps get the same one.
    fn run(
        &self,
        mut command: Command,
        stage: &'static str,
        log_path: &Path,
        step: &BuildStep<'_>,
        jail: Option<&Jail>,
    ) -> Result<i32, BuildError> {
        for key in REMOVED_VARIABLES {
            command.env_remove(key);
        }
        step.selection.apply_environment(&mut command);
        for (variable, choice) in [("CC", &step.selection.c), ("CXX", &step.selection.cxx)] {
            if let Some(compiler) = &choice.compiler {
                command.env(variable, compiler_variable(compiler)?);
            }
        }
        for (key, value) in &step.request.configuration.extra_env {
            command.env(key, value);
        }
        step.dependencies
            .apply_environment(&mut command, step.selection)?;

        let display = crate::core::process::describe_command(&command);
        let mut command = confine(jail, command)?;
        let output = run_step(&mut command, log_path, &display, step.request).map_err(|e| {
            BuildError::MissingMeson(format!(
                "failed to launch Meson {stage} at '{}': {e}",
                self.bin.display()
            ))
        })?;
        if !output.status.success() {
            return Err(BuildError::MesonFailed {
                stage,
                exit_code: output.status.code(),
                log_path: log_path.to_path_buf(),
                // Meson reports errors on stdout.
                summary: with_hint(extract_log_tail(&failure_text(&output), 20), jail),
                command: display,
                build_dir: step.build_dir.to_path_buf(),
            });
        }
        Ok(output.status.code().unwrap_or(0))
    }

    /// Meson and Ninja bookkeeping, object directories and intermediate files.
    pub(super) fn is_build_internal(&self, file_name: &str) -> bool {
        matches!(
            file_name,
            "meson-private" | "meson-info" | "meson-logs" | "meson-uninstalled"
        ) || file_name == "compile_commands.json"
            || file_name.starts_with(".ninja")
            || [".ninja", ".p", ".o", ".obj", ".d"]
                .iter()
                .any(|suffix| file_name.ends_with(suffix))
    }

    pub(super) fn check_installable(&self, build_dir: &Path) -> Result<(), InstallError> {
        if self.is_configured(build_dir) {
            Ok(())
        } else {
            Err(InstallError::MissingMesonConfig(build_dir.to_path_buf()))
        }
    }

    /// Runs `meson install` into `staging_dir` as `DESTDIR`, logging to the
    /// build's `install.log`, then moves `usr/local` up to the staging root.
    pub(super) fn install_into(
        &self,
        build: &BuildResult,
        staging_dir: &Path,
        jail: Option<Jail>,
    ) -> Result<(), InstallError> {
        let jail = jail.as_ref();
        // A relative DESTDIR would be resolved against the build directory.
        let destdir = std::path::absolute(staging_dir).map_err(InstallError::Io)?;
        let mut command = Command::new(&self.bin);
        for key in REMOVED_VARIABLES {
            command.env_remove(key);
        }
        command
            .arg("install")
            .arg("-C")
            .arg(&build.build_dir)
            .arg("--no-rebuild")
            .arg("--destdir")
            .arg(&destdir);
        let display = crate::core::process::describe_command(&command);
        let output = confine(jail, command)?.output().map_err(InstallError::Io)?;

        let log_path = build.logs_dir.join("install.log");
        if let Ok(mut log) = fs::File::create(&log_path) {
            let _ = writeln!(log, "$ {display}\n\n=== STDOUT ===");
            let _ = log.write_all(&output.stdout);
            let _ = writeln!(log, "\n=== STDERR ===");
            let _ = log.write_all(&output.stderr);
        }
        if !output.status.success() {
            let text = [&output.stdout[..], &output.stderr[..]].concat();
            return Err(InstallError::MesonInstallFailed {
                exit_code: output.status.code(),
                log_path,
                summary: with_hint(extract_log_tail(&String::from_utf8_lossy(&text), 10), jail),
            });
        }
        if jail.is_some() {
            check_staging(staging_dir).map_err(InstallError::SecurityViolation)?;
        }
        promote_unwrapped_prefix(staging_dir)
    }
}

/// The first line of `<program> --version`, which must be at least `minimum`.
fn tool_version(name: &str, program: &Path, minimum: (u32, u32)) -> Result<String, BuildError> {
    let missing = |reason: String| {
        BuildError::MissingMeson(format!(
            "{name} {}.{} or newer is required: {reason}",
            minimum.0, minimum.1
        ))
    };
    let output = Command::new(program)
        .arg("--version")
        .output()
        .map_err(|e| missing(format!("failed to execute '{}': {e}", program.display())))?;
    if !output.status.success() {
        return Err(missing(format!(
            "'{} --version' failed with {}",
            program.display(),
            output.status
        )));
    }
    let version = String::from_utf8_lossy(&output.stdout)
        .lines()
        .next()
        .unwrap_or_default()
        .trim()
        .to_string();
    if release(&version).is_some_and(|found| found >= minimum) {
        Ok(version)
    } else {
        Err(missing(format!("found version '{version}'")))
    }
}

fn release(version: &str) -> Option<(u32, u32)> {
    let mut parts = version.split('.');
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

/// A `CC`/`CXX` value Meson splits back into exactly this program and its
/// arguments. Meson splits these variables with POSIX shell rules.
fn compiler_variable(compiler: &SelectedCompiler) -> Result<OsString, BuildError> {
    let program = compiler.path.to_str().ok_or_else(|| {
        BuildError::InvalidConfiguration(format!(
            "compiler path '{}' is not valid UTF-8",
            compiler.path.display()
        ))
    })?;
    let words = std::iter::once(program)
        .chain(compiler.args.iter().map(String::as_str))
        .map(quote)
        .collect::<Vec<_>>();
    Ok(words.join(" ").into())
}

fn quote(word: &str) -> String {
    let plain = !word.is_empty()
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._-+=:,@%".contains(c));
    if plain {
        word.to_string()
    } else {
        format!("'{}'", word.replace('\'', r#"'"'"'"#))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_are_compared_by_major_and_minor() {
        assert_eq!(release("1.10.2"), Some((1, 10)));
        assert_eq!(release("1.13.0.git"), Some((1, 13)));
        assert_eq!(release("unknown"), None);
        assert!(release("1.9.0").unwrap() < MINIMUM_MESON);
    }

    #[test]
    fn compiler_words_are_quoted_only_when_needed() {
        let compiler = SelectedCompiler {
            path: PathBuf::from("/opt/my tools/gcc"),
            args: vec!["-m64".into(), "a'b".into()],
        };
        assert_eq!(
            compiler_variable(&compiler).unwrap(),
            OsString::from(r#"'/opt/my tools/gcc' -m64 'a'"'"'b'"#)
        );
    }

    #[test]
    fn managed_meson_options_are_rejected() {
        let config = BuildConfiguration {
            meson_args: vec!["-Dleaf=on".into(), "--prefix=/opt/leaf".into()],
            ..Default::default()
        };
        let err = validate_meson_args(&config.meson_args).unwrap_err();
        assert!(err.to_string().contains("--prefix"));
        assert!(validate_meson_args(&["-Dleaf=on".into()]).is_ok());
    }

    #[test]
    fn a_missing_meson_and_cmake_arguments_are_reported() {
        let meson = Meson {
            bin: PathBuf::from("/nonexistent/meson"),
            ..Default::default()
        };
        assert!(matches!(
            meson.detect(&BuildConfiguration::default(), None),
            Err(BuildError::MissingMeson(_))
        ));
        let config = BuildConfiguration {
            cmake_args: vec!["-DX=1".into()],
            ..Default::default()
        };
        assert!(matches!(
            meson.detect(&config, None),
            Err(BuildError::InvalidConfiguration(_))
        ));
    }
}
