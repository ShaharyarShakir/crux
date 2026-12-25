//! User-level binary cache configuration.
//!
//! Read only from `$CRUX_HOME/binary-cache.toml` or `~/.crux/binary-cache.toml`.
//! Nothing in a project (`crux.toml`, `.crux/`) and no `config.toml` is
//! consulted, so a cloned project cannot name its own caches or keys.

use super::BinaryCacheError;
use super::keys::TrustedKey;
use super::location::Location;
use serde::Deserialize;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// File name of the user-level configuration.
pub const CONFIG_FILENAME: &str = "binary-cache.toml";

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfigFile {
    #[serde(default)]
    caches: Vec<String>,
    #[serde(default)]
    trusted_keys: Vec<String>,
    #[serde(default)]
    strict: bool,
    #[serde(default)]
    record_builds: bool,
}

/// The effective binary cache settings of one command.
#[derive(Debug, Default)]
pub struct BinaryCacheConfig {
    pub caches: Vec<Location>,
    pub trusted_keys: Vec<TrustedKey>,
    /// A rejected entry is an error instead of a source build.
    pub strict: bool,
    record_builds: bool,
    disabled: bool,
}

impl BinaryCacheConfig {
    /// Whether dependencies may be installed from a cache.
    pub fn enabled(&self) -> bool {
        !self.disabled && !self.caches.is_empty() && !self.trusted_keys.is_empty()
    }

    /// Whether source builds are recorded so that they can be published.
    pub fn records_builds(&self) -> bool {
        self.record_builds || !self.caches.is_empty()
    }

    pub fn trusts(&self, key_id: &str) -> bool {
        self.trusted_keys.iter().any(|key| key.id() == key_id)
    }

    /// Loads the user's configuration for a command run on `project_dir`,
    /// applying the command-line switches. No file means all defaults.
    pub fn load(project_dir: &Path) -> Result<Self, BinaryCacheError> {
        let mut config = match user_config_path() {
            Some(path) => Self::load_file(&path, project_dir)?,
            None => Self::default(),
        };
        config.disabled = DISABLED.load(Ordering::Relaxed);
        config.strict |= STRICT.load(Ordering::Relaxed);
        Ok(config)
    }

    fn load_file(path: &Path, project_dir: &Path) -> Result<Self, BinaryCacheError> {
        if !path.is_file() {
            return Ok(Self::default());
        }
        let fail = |msg: String| BinaryCacheError::Config(format!("'{}': {msg}", path.display()));
        // A home directory inside the project would hand it the configuration.
        if let (Ok(file), Ok(project)) = (fs::canonicalize(path), fs::canonicalize(project_dir))
            && file.starts_with(&project)
        {
            return Err(fail(
                "it is inside the project, which must not choose caches or keys; \
                 point CRUX_HOME outside the project"
                    .to_string(),
            ));
        }
        let file: ConfigFile = toml::from_str(&fs::read_to_string(path)?)
            .map_err(|err| fail(err.message().to_string()))?;
        Ok(Self {
            caches: file
                .caches
                .iter()
                .map(|cache| Location::parse(cache))
                .collect::<Result<_, _>>()
                .map_err(|err| fail(err.to_string()))?,
            trusted_keys: file
                .trusted_keys
                .iter()
                .map(|key| TrustedKey::parse(key))
                .collect::<Result<_, _>>()
                .map_err(|err| fail(err.to_string()))?,
            strict: file.strict,
            record_builds: file.record_builds,
            disabled: false,
        })
    }
}

/// Where the user's configuration lives. A relative base directory would be
/// resolved inside whatever project the command runs in, so it is not used.
pub fn user_config_path() -> Option<PathBuf> {
    let absolute = |key: &str| {
        std::env::var_os(key)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    };
    match std::env::var_os("CRUX_HOME").filter(|value| !value.is_empty()) {
        Some(_) => absolute("CRUX_HOME").map(|home| home.join(CONFIG_FILENAME)),
        None => absolute("HOME").map(|home| home.join(".crux").join(CONFIG_FILENAME)),
    }
}

static DISABLED: AtomicBool = AtomicBool::new(false);
static STRICT: AtomicBool = AtomicBool::new(false);

/// Removes `--no-binary-cache` and `--strict-binary-cache` from the arguments
/// of `build` and `install`, and applies them to this command.
pub(crate) fn take_cli_options(mut args: Vec<String>) -> Vec<String> {
    let accepts = matches!(args.first().map(String::as_str), Some("build" | "install"));
    let (mut disabled, mut strict) = (false, false);
    let mut index = 1;
    while accepts && index < args.len() && args[index] != "--" {
        match args[index].as_str() {
            "--no-binary-cache" => disabled = true,
            "--strict-binary-cache" => strict = true,
            _ => {
                index += 1;
                continue;
            }
        }
        args.remove(index);
    }
    DISABLED.store(disabled, Ordering::Relaxed);
    STRICT.store(strict, Ordering::Relaxed);
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switches_are_taken_only_from_build_and_install() {
        let args = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            take_cli_options(args(&["run", "--", "--no-binary-cache"])),
            args(&["run", "--", "--no-binary-cache"])
        );
        assert_eq!(
            take_cli_options(args(&["check", "--no-binary-cache"])),
            args(&["check", "--no-binary-cache"])
        );
    }
}
