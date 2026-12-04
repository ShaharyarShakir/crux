//! `--target <name>`: reading the option and resolving the selected target.

use crate::build::target::TargetToolchain;
use crate::cli::CliError;
use crate::project::manifest::{MANIFEST_FILENAME, load_targets};
use crate::project::targets::TargetConfig;
use crate::resolution::lockfile::Lockfile;
use std::io::Write;
use std::path::Path;
use std::sync::Arc;

/// The resolved target of one command; `None` is a build for this machine.
pub(crate) type SelectedTarget = Option<Arc<TargetToolchain>>;

/// Removes `--target <name>` from the arguments of the commands that take it.
/// It is read apart from the command's own options, and not past `--`.
pub(crate) fn take_target_option(
    mut args: Vec<String>,
) -> Result<(Option<String>, Vec<String>), CliError> {
    let accepts = match args.first().map(String::as_str) {
        Some("build" | "run" | "install") => true,
        Some("integrate") => args.get(1).is_some_and(|arg| arg == "cmake"),
        _ => false,
    };
    let mut target = None;
    let mut index = 1;
    while accepts && index < args.len() && args[index] != "--" {
        let value = if args[index] == "--target" {
            args.remove(index);
            if args.get(index).is_none_or(|value| value.starts_with('-')) {
                return Err(CliError::MissingArgumentValue("--target".to_string()));
            }
            args.remove(index)
        } else if let Some(value) = args[index].strip_prefix("--target=") {
            let value = value.to_string();
            args.remove(index);
            value
        } else {
            index += 1;
            continue;
        };
        if value.is_empty() {
            return Err(CliError::MissingArgumentValue("--target".to_string()));
        }
        if target.replace(value).is_some() {
            return Err(CliError::General(
                "error: --target can be given only once".to_string(),
            ));
        }
    }
    Ok((target, args))
}

fn fail<E: Write>(stderr: &mut E, message: String) -> CliError {
    writeln!(stderr, "error: {message}").ok();
    CliError::General(message)
}

/// The declaration of the target `name` in the project's manifest.
pub(crate) fn declared_target<E: Write>(
    project_dir: &Path,
    name: &str,
    stderr: &mut E,
) -> Result<TargetConfig, CliError> {
    if !project_dir.join(MANIFEST_FILENAME).is_file() {
        return Err(fail(
            stderr,
            format!("--target needs a project: no {MANIFEST_FILENAME} found"),
        ));
    }
    let mut targets = load_targets(project_dir).map_err(|err| fail(stderr, err.to_string()))?;
    targets.remove(name).ok_or_else(|| {
        let declared = targets.keys().cloned().collect::<Vec<_>>();
        let hint = if declared.is_empty() {
            format!("declare it as [target.{name}] in {MANIFEST_FILENAME}")
        } else {
            format!("declared targets: {}", declared.join(", "))
        };
        fail(stderr, format!("unknown target '{name}'; {hint}"))
    })
}

/// Resolves the target named on the command line, if any, and says what it is
/// and which environment variables it does not use.
pub(crate) fn select_target<E: Write>(
    project_dir: &Path,
    name: Option<&str>,
    stderr: &mut E,
) -> Result<SelectedTarget, CliError> {
    let Some(name) = name else {
        return Ok(None);
    };
    let config = declared_target(project_dir, name, stderr)?;
    let project_dir = std::path::absolute(project_dir)?;
    let target = TargetToolchain::resolve(&project_dir, config).map_err(|err| {
        writeln!(stderr, "error: {err}").ok();
        CliError::Build(Box::new(err))
    })?;
    writeln!(
        stderr,
        "Target '{name}': {} ({})",
        target.config.triple,
        target.c.version_line()
    )?;
    let ignored = TargetToolchain::ignored_variables_in_use();
    if !ignored.is_empty() {
        writeln!(
            stderr,
            "note: not used for target '{name}': {}",
            ignored.join(", ")
        )?;
    }
    Ok(Some(Arc::new(target)))
}

/// Every package a target configures must be one the project depends on.
pub(crate) fn check_package_overrides<E: Write>(
    target: &SelectedTarget,
    lockfile: &Lockfile,
    stderr: &mut E,
) -> Result<(), CliError> {
    let Some(target) = target else {
        return Ok(());
    };
    for package in target.config.packages.keys() {
        if !lockfile.packages.iter().any(|p| p.name.as_str() == package) {
            return Err(fail(
                stderr,
                format!(
                    "[target.{}.packages.{package}] names a package that is not a dependency of \
                     this project",
                    target.config.name
                ),
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn take(args: &[&str]) -> Result<(Option<String>, Vec<String>), CliError> {
        take_target_option(args.iter().map(|a| a.to_string()).collect())
    }

    #[test]
    fn the_option_is_taken_only_where_it_applies() {
        let (target, rest) = take(&["build", "--release", "--target", "board"]).unwrap();
        assert_eq!(target.as_deref(), Some("board"));
        assert_eq!(rest, ["build", "--release"]);
        assert_eq!(
            take(&["integrate", "cmake", "--target=board"]).unwrap().0,
            Some("board".to_string())
        );

        // The application's own arguments, and commands without targets.
        for args in [
            &["run", "--", "--target", "x"][..],
            &["lock", "--target", "x"],
        ] {
            let (target, rest) = take(args).unwrap();
            assert_eq!(target, None);
            assert_eq!(rest, args);
        }
        for args in [
            &["build", "--target"][..],
            &["build", "--target", "--release"],
            &["build", "--target="],
            &["build", "--target", "a", "--target", "b"],
        ] {
            assert!(take(args).is_err(), "{args:?}");
        }
    }
}
