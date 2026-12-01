//! `[build] linker_script`, `[build] post_build` and `[run] command`.
//!
//! These are kept apart from [`BuildSettings`](super::BuildSettings) and
//! [`Manifest`](super::Manifest) so that adding them leaves those public types
//! unchanged. They apply to the root application only: dependencies are built
//! from their `package.toml` and their `crux.toml` is never consulted.

use serde::Deserialize;

/// Raw `[run]` table as written in `crux.toml`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawRunSettings {
    pub command: Vec<String>,
}

/// The validated settings. The default is "none configured".
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ProjectCommands {
    /// As declared; relative paths are relative to the project root.
    pub linker_script: Option<String>,
    /// Argument arrays run in order after a successful application build.
    pub post_build: Vec<Vec<String>>,
    /// Argument array that `crux run` executes instead of the application.
    pub run: Option<Vec<String>>,
}

/// Checks an argument array: a program followed by arguments.
fn validate_command(key: &str, command: &[String]) -> Result<(), String> {
    if command.first().is_none_or(|program| program.is_empty()) {
        return Err(format!(
            "{key} must be a non-empty array starting with a program, such as \
             [\"sh\", \"scripts/run.sh\"]"
        ));
    }
    if command.iter().any(|argument| argument.contains('\0')) {
        return Err(format!("{key} contains a NUL character"));
    }
    Ok(())
}

impl ProjectCommands {
    pub(crate) fn new(
        linker_script: Option<String>,
        post_build: Vec<Vec<String>>,
        run: Option<RawRunSettings>,
    ) -> Result<Self, String> {
        if let Some(script) = &linker_script
            && (script.trim().is_empty() || script.chars().any(char::is_control))
        {
            return Err(
                "[build] linker_script must be a path without control characters".to_string(),
            );
        }
        for (index, command) in post_build.iter().enumerate() {
            validate_command(&format!("[build] post_build entry {}", index + 1), command)?;
        }
        if let Some(run) = &run {
            validate_command("[run] command", &run.command)?;
        }
        Ok(Self {
            linker_script,
            post_build,
            run: run.map(|run| run.command),
        })
    }
}
