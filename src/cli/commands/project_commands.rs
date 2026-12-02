//! Running `[build] post_build` and `[run] command`, or a target's own.
//!
//! These are arbitrary programs chosen by the project. They are started from an
//! argument array without a shell, and each one is printed to stderr first, even
//! with `--quiet`.

use crate::build::AppBuildModel;
use crate::cli::CliError;
use crate::cli::commands::run::{add_runtime_directories, exit_code_from_status};
use crate::core::process::describe_command;
use crate::project::commands::ProjectCommands;
use crate::project::manifest::load_project_commands;
use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::path::Path;
use std::process::{Command, ExitStatus};

pub(crate) fn load_commands<E: Write>(
    project_dir: &Path,
    stderr: &mut E,
) -> Result<ProjectCommands, CliError> {
    load_project_commands(project_dir).map_err(|err| {
        let message = err.to_string();
        writeln!(stderr, "error: {message}").ok();
        CliError::General(message)
    })
}

/// What a command can refer to: `{artifact}`, `{out_dir}` and `{profile}` in
/// its arguments, and the matching `CRUX_*` environment variables.
struct Values<'a> {
    artifact: &'a Path,
    model: &'a AppBuildModel,
    /// The `--target` name; `{target}` is left as written without one.
    target: Option<&'a str>,
}

impl Values<'_> {
    /// Replaces the placeholders in one argument. The result stays one
    /// argument, and other braces are kept as written.
    fn expand(&self, argument: &str) -> OsString {
        let mut values = vec![
            ("{artifact}", self.artifact.as_os_str()),
            ("{out_dir}", self.model.layout.profile_dir.as_os_str()),
            ("{profile}", OsStr::new(self.model.profile.as_str())),
        ];
        if let Some(target) = self.target {
            values.push(("{target}", OsStr::new(target)));
        }
        expand(argument, &values)
    }

    /// The command to start in the project root.
    fn command(&self, argv: &[String]) -> Command {
        let mut arguments = argv.iter().map(|argument| self.expand(argument));
        let program = arguments.next().unwrap_or_default();
        // A relative program path is relative to the project, as arguments are.
        let program = if Path::new(&program).components().count() > 1 {
            self.model.project_root.join(&program).into_os_string()
        } else {
            program
        };
        let mut command = Command::new(program);
        command
            .args(arguments)
            .current_dir(&self.model.project_root)
            .env("CRUX_ARTIFACT", self.artifact)
            .env("CRUX_OUT_DIR", &self.model.layout.profile_dir)
            .env("CRUX_PROFILE", self.model.profile.as_str())
            .env("CRUX_PROJECT_DIR", &self.model.project_root);
        if let Some(target) = self.target {
            command.env("CRUX_TARGET", target);
        }
        command
    }
}

fn expand(argument: &str, values: &[(&str, &OsStr)]) -> OsString {
    let mut out = OsString::new();
    let mut rest = argument;
    while let Some(start) = rest.find('{') {
        out.push(&rest[..start]);
        rest = &rest[start..];
        match values.iter().find(|(name, _)| rest.starts_with(name)) {
            Some((name, value)) => {
                out.push(value);
                rest = &rest[name.len()..];
            }
            None => {
                out.push("{");
                rest = &rest[1..];
            }
        }
    }
    out.push(rest);
    out
}

/// Starts `command` with the terminal's streams and waits for it.
fn execute<W: Write, E: Write>(
    command: &mut Command,
    kind: &str,
    stdout: &mut W,
    stderr: &mut E,
) -> Result<(ExitStatus, String), CliError> {
    let display = describe_command(command);
    writeln!(stderr, "Running {kind} command: {display}")?;
    stdout.flush()?;
    stderr.flush()?;
    match command.status() {
        Ok(status) => Ok((status, display)),
        Err(err) => {
            let message = format!(
                "{kind} command could not be started: {err}\n  command: {display}\n  \
                 check that the program exists, is on PATH or is a path relative to the \
                 project root, and is executable"
            );
            writeln!(stderr, "error: {message}")?;
            Err(CliError::General(message))
        }
    }
}

/// Runs the post-build commands in order and stops at the first failure.
pub(crate) fn run_post_build<W: Write, E: Write>(
    commands: &ProjectCommands,
    model: &AppBuildModel,
    artifact: &Path,
    target: Option<&str>,
    stdout: &mut W,
    stderr: &mut E,
) -> Result<(), CliError> {
    let values = Values {
        artifact,
        model,
        target,
    };
    for argv in &commands.post_build {
        let mut command = values.command(argv);
        let (status, display) = execute(&mut command, "post-build", stdout, stderr)?;
        if !status.success() {
            let message = format!(
                "post-build command failed ({status}); the build is not complete\n  \
                 command: {display}\n  the application was built at '{}'",
                artifact.display()
            );
            writeln!(stderr, "error: {message}")?;
            return Err(CliError::General(message));
        }
    }
    Ok(())
}

/// Runs `[run] command` in place of the application. `extra` are the arguments
/// after `--`, passed on unchanged. The command's exit code is propagated.
pub(crate) fn run_custom<W: Write, E: Write>(
    argv: &[String],
    extra: &[String],
    model: &AppBuildModel,
    artifact: &Path,
    target: Option<&str>,
    stdout: &mut W,
    stderr: &mut E,
) -> Result<(), CliError> {
    let values = Values {
        artifact,
        model,
        target,
    };
    let mut command = values.command(argv);
    command.args(extra);
    add_runtime_directories(&mut command, &model.dependencies.runtime_directories())
        .map_err(|err| CliError::General(err.to_string()))?;
    let (status, _) = execute(&mut command, "run", stdout, stderr)?;
    if status.success() {
        Ok(())
    } else {
        Err(CliError::AppExit(exit_code_from_status(status)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_known_placeholders_are_replaced_once() {
        let values = [
            ("{out_dir}", OsStr::new("/a b/{profile}")),
            ("{profile}", OsStr::new("debug")),
        ];
        assert_eq!(
            expand("{out_dir}/os-{profile}.iso", &values),
            OsString::from("/a b/{profile}/os-debug.iso")
        );
        for literal in ["{}", "{unknown}", "{{", "a{", "${HOME}"] {
            assert_eq!(expand(literal, &values), OsString::from(literal));
        }
        assert_eq!(expand("{{profile}}", &values), OsString::from("{debug}"));
    }
}
