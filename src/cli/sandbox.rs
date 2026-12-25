//! Whether dependency builds are sandboxed: the `--sandbox` / `--no-sandbox`
//! flags, then `CRUX_SANDBOX`, then the user's `config.toml`, and off without
//! any of them. A project's `.crux/config.toml` can turn the sandbox on, never
//! off.

use crate::build::sandbox::Sandbox;
use crate::cli::CliError;
use std::cell::Cell;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

thread_local! {
    /// The flag of the running command.
    static FLAG: Cell<Option<bool>> = const { Cell::new(None) };
}

/// Restores the previous flag when dropped.
pub(crate) struct FlagGuard(Option<bool>);

impl Drop for FlagGuard {
    fn drop(&mut self) {
        FLAG.set(self.0);
    }
}

pub(crate) fn set_flag(flag: Option<bool>) -> FlagGuard {
    FlagGuard(FLAG.replace(flag))
}

/// Removes `--sandbox` and `--no-sandbox` from the arguments of the commands
/// that build dependencies, not past `--`.
pub(crate) fn take_sandbox_flags(
    mut args: Vec<String>,
) -> Result<(Option<bool>, Vec<String>), CliError> {
    let accepts = matches!(
        args.first().map(String::as_str),
        Some("build" | "run" | "install" | "add")
    );
    let mut flag = None;
    let mut index = 1;
    while accepts && index < args.len() && args[index] != "--" {
        let value = match args[index].as_str() {
            "--sandbox" => true,
            "--no-sandbox" => false,
            _ => {
                index += 1;
                continue;
            }
        };
        if flag.replace(value).is_some_and(|old| old != value) {
            return Err(CliError::General(
                "'--sandbox' cannot be combined with '--no-sandbox'".to_string(),
            ));
        }
        args.remove(index);
    }
    Ok((flag, args))
}

/// The sandbox for dependency builds of the project in `project_dir`, or
/// `None` when they run unconfined.
pub(crate) fn resolve<W: Write>(
    project_dir: &Path,
    stderr: &mut W,
) -> Result<Option<Arc<Sandbox>>, CliError> {
    let fail = |stderr: &mut W, message: String| {
        writeln!(stderr, "error: {message}").ok();
        CliError::General(message)
    };
    let environment = std::env::var_os("CRUX_SANDBOX");
    let settings = read_settings(
        project_dir,
        std::env::var_os("CRUX_CONFIG_PATH").map(PathBuf::from),
        user_config_dir(),
    )
    .and_then(|(user, project)| {
        let environment = match environment.as_ref().map(|v| v.to_str()) {
            Some(Some(value)) if value.trim().is_empty() => None,
            Some(value) => Some(parse("CRUX_SANDBOX", value.unwrap_or("?"))?),
            None => None,
        };
        Ok((environment, user, project))
    });
    let (environment, user, project) = match settings {
        Ok(settings) => settings,
        // An explicit flag overrides every other setting, broken or not.
        Err(message) if FLAG.get().is_none() => return Err(fail(stderr, message)),
        Err(_) => (None, None, None),
    };
    let on = decide(FLAG.get(), environment, user, project);
    if project == Some(false) && on {
        writeln!(
            stderr,
            "warning: ignoring 'sandbox = \"off\"' in the project's .crux/config.toml; \
             a project cannot turn the sandbox off"
        )?;
    }
    Ok(on.then(Arc::default))
}

fn decide(
    flag: Option<bool>,
    environment: Option<bool>,
    user: Option<bool>,
    project: Option<bool>,
) -> bool {
    flag.or(environment)
        .unwrap_or_else(|| project == Some(true) || user == Some(true))
}

fn parse(source: &str, value: &str) -> Result<bool, String> {
    match value.trim().to_ascii_lowercase().as_str() {
        "on" | "1" | "true" | "yes" => Ok(true),
        "off" | "0" | "false" | "no" => Ok(false),
        _ => Err(format!(
            "invalid sandbox setting '{value}' in {source}: use 'on' or 'off'"
        )),
    }
}

/// Where the user's own `config.toml` lives. Unlike
/// [`crate::registry::config::config_file_path`], never inside a project.
fn user_config_dir() -> Option<PathBuf> {
    std::env::var_os("CRUX_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".crux")))
}

/// The `sandbox` key of the user's and of the project's configuration.
/// `explicit` is `CRUX_CONFIG_PATH`, which replaces both.
fn read_settings(
    project_dir: &Path,
    explicit: Option<PathBuf>,
    user_dir: Option<PathBuf>,
) -> Result<(Option<bool>, Option<bool>), String> {
    if let Some(path) = explicit {
        return Ok((read_setting(&path)?, None));
    }
    let user_path = user_dir.map(|dir| dir.join("config.toml"));
    let project_path = project_dir.join(".crux").join("config.toml");
    let user = match &user_path {
        Some(path) => read_setting(path)?,
        None => None,
    };
    let same = |a: &Path, b: &Path| matches!((fs::canonicalize(a), fs::canonicalize(b)), (Ok(a), Ok(b)) if a == b);
    // In the home directory the two are one file, and it is the user's.
    let project = if user_path.is_some_and(|user| same(&user, &project_path)) {
        None
    } else {
        read_setting(&project_path)?
    };
    Ok((user, project))
}

fn read_setting(path: &Path) -> Result<Option<bool>, String> {
    let Ok(text) = fs::read_to_string(path) else {
        return Ok(None);
    };
    let source = format!("'{}'", path.display());
    let table = match toml::from_str::<toml::Table>(&text) {
        Ok(table) => table,
        // Other commands report a broken file; only fail here when it may
        // have asked for the sandbox.
        Err(err) if text.contains("sandbox") => {
            return Err(format!("failed to parse {source}: {err}"));
        }
        Err(_) => return Ok(None),
    };
    match table.get("sandbox") {
        Some(toml::Value::String(value)) => parse(&source, value).map(Some),
        Some(other) => parse(&source, &other.to_string()).map(Some),
        None => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flag_then_environment_then_configuration() {
        let (on, off) = (Some(true), Some(false));
        assert!(!decide(None, None, None, None));
        assert!(decide(on, off, off, off));
        assert!(!decide(off, on, on, on));
        assert!(decide(None, on, off, None));
        assert!(!decide(None, off, on, on));
        assert!(decide(None, None, on, None));
        // A project turns it on, never off.
        assert!(decide(None, None, off, on));
        assert!(decide(None, None, on, off));
        assert!(!decide(None, None, None, off));
    }

    #[test]
    fn the_flags_are_read_before_the_separator_only() {
        let args = |line: &str| line.split(' ').map(str::to_string).collect::<Vec<_>>();
        let (flag, rest) = take_sandbox_flags(args("run --sandbox -- --no-sandbox")).unwrap();
        assert_eq!(flag, Some(true));
        assert_eq!(rest, args("run -- --no-sandbox"));
        assert!(take_sandbox_flags(args("build --sandbox --no-sandbox")).is_err());
        assert_eq!(take_sandbox_flags(args("check --sandbox")).unwrap().0, None);
    }

    #[test]
    fn user_and_project_files_are_read_apart() {
        let root = std::env::temp_dir().join(format!(
            "crux_sandbox_settings_{}",
            crate::core::filesystem::unique_temp_suffix()
        ));
        let (user, project) = (root.join("user"), root.join("project"));
        fs::create_dir_all(&user).unwrap();
        fs::create_dir_all(project.join(".crux")).unwrap();
        fs::write(user.join("config.toml"), "sandbox = \"on\"\n").unwrap();
        fs::write(project.join(".crux/config.toml"), "sandbox = \"off\"\n").unwrap();
        let read = |explicit| read_settings(&project, explicit, Some(user.clone()));
        assert_eq!(read(None).unwrap(), (Some(true), Some(false)));
        assert_eq!(
            read(Some(project.join(".crux/config.toml"))).unwrap(),
            (Some(false), None)
        );
        fs::write(user.join("config.toml"), "sandbox = \"maybe\"\n").unwrap();
        assert!(read(None).is_err());
        let _ = fs::remove_dir_all(root);
    }
}
