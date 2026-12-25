//! The binary cache as `build` and `install` see it. With no configuration
//! every method does nothing and adds no output.

use super::BinaryCacheError;
use super::config::BinaryCacheConfig;
use super::publish::{self, Built};
use super::restore::{self, Candidate};
use crate::build::BuildResult;
use crate::cli::CliError;
use crate::install::{InstallResult, read_binary_cache_origin};
use std::io::Write;
use std::path::Path;

pub(crate) struct Session {
    config: BinaryCacheConfig,
}

impl Session {
    pub(crate) fn load<E: Write + ?Sized>(
        project_dir: &Path,
        stderr: &mut E,
    ) -> Result<Self, CliError> {
        let config = BinaryCacheConfig::load(project_dir).map_err(|err| {
            writeln!(stderr, "error: {err}").ok();
            CliError::General(format!("error: {err}"))
        })?;
        Ok(Self { config })
    }

    pub(crate) fn enabled(&self) -> bool {
        self.config.enabled()
    }

    /// The installation from a cache, or `None` to build from source.
    pub(crate) fn restore<E: Write + ?Sized>(
        &self,
        candidate: &Candidate<'_>,
        stderr: &mut E,
    ) -> Result<Option<InstallResult>, CliError> {
        restore::try_restore(&self.config, candidate, stderr)
    }

    /// Whether `--force` has to recompile, so that the build gets a record.
    pub(crate) fn rebuild_for_record(&self, force: bool) -> bool {
        force && self.config.records_builds()
    }

    /// Records a finished source build. A failure only affects publishing.
    pub(crate) fn record_build<E: Write + ?Sized>(
        &self,
        built: Built<'_>,
        result: &BuildResult,
        stderr: &mut E,
    ) {
        warn_unrecorded(publish::record_build(&self.config, &built, result), stderr);
    }

    pub(crate) fn record_install<E: Write + ?Sized>(
        &self,
        build: &BuildResult,
        install: &InstallResult,
        stderr: &mut E,
    ) {
        warn_unrecorded(publish::record_install(build, install), stderr);
    }

    /// Whether the installation in `install_dir` came from a cache that this
    /// command may not use: disabled, or its signer is no longer trusted.
    pub(crate) fn must_replace(&self, install_dir: &Path) -> bool {
        read_binary_cache_origin(install_dir)
            .is_some_and(|origin| !self.config.enabled() || !self.config.trusts(&origin.key_id))
    }

    /// Where an installation came from, to append to its report line. Empty
    /// while the cache is off.
    pub(crate) fn origin_note(&self, install: &InstallResult) -> String {
        if !self.enabled() {
            return String::new();
        }
        match read_binary_cache_origin(&install.install_dir) {
            Some(origin) => format!(" [from binary cache, key {}]", origin.key_id),
            None => " [from source]".to_string(),
        }
    }
}

fn warn_unrecorded<E: Write + ?Sized>(result: Result<(), BinaryCacheError>, stderr: &mut E) {
    if let Err(err) = result {
        writeln!(
            stderr,
            "warning: this build cannot be published to a binary cache: {err}"
        )
        .ok();
    }
}
