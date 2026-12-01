//! The compiler environment of one application build.
//!
//! It is resolved with the same rules as package builds ([`super::selection`]),
//! once per build, and the resolved values are used for the fingerprint and for
//! every CMake invocation, so the two cannot disagree.

use super::selection::{FLAG_VARIABLES, select_compiler};
use crate::project::manifest::ProjectLanguage;
use std::ffi::{OsStr, OsString};
use std::path::Path;
use std::process::Command;

/// Compiler arguments and ambient flags of an application build.
#[derive(Debug, Clone)]
pub(crate) struct AppEnvironment {
    /// Fixed arguments of a compiler command such as `ccache gcc`.
    compiler_args: Vec<String>,
    /// `CFLAGS`, `CXXFLAGS` and `LDFLAGS`; `None` means unset.
    flags: [(&'static str, Option<OsString>); 3],
}

impl AppEnvironment {
    /// Reads the environment for a build using the compiler at `compiler`.
    pub(crate) fn resolve(language: ProjectLanguage, compiler: &Path) -> Self {
        // The arguments belong to the selected program only. A caller that put
        // another compiler into the build model gets that compiler as is.
        let compiler_args = select_compiler(language)
            .ok()
            .filter(|selected| selected.path == compiler)
            .map(|selected| selected.args)
            .unwrap_or_default();
        Self {
            compiler_args,
            flags: FLAG_VARIABLES.map(|key| (key, std::env::var_os(key))),
        }
    }

    pub(crate) fn compiler_args(&self) -> &[String] {
        &self.compiler_args
    }

    /// The compiler as CMake reads it: a list of program and fixed arguments.
    pub(crate) fn cmake_compiler(&self, compiler: &Path) -> OsString {
        let mut value = compiler.as_os_str().to_os_string();
        for arg in &self.compiler_args {
            value.push(";");
            value.push(arg);
        }
        value
    }

    /// Labelled fingerprint inputs. An unset variable adds nothing and an empty
    /// one adds an empty field.
    pub(crate) fn fingerprint_fields(&self) -> Vec<(&'static str, &[u8])> {
        let args = self
            .compiler_args
            .iter()
            .map(|arg| ("compiler.arg", arg.as_bytes()));
        let flags = self.flags.iter().filter_map(|(key, value)| {
            let value: &OsStr = value.as_ref()?;
            Some((*key, value.as_encoded_bytes()))
        });
        args.chain(flags).collect()
    }

    /// Gives `command` exactly the fingerprinted values. Absent variables are
    /// removed so that CMake cannot pick up anything else.
    pub(crate) fn apply(&self, command: &mut Command) {
        for (key, value) in &self.flags {
            match value {
                Some(value) => command.env(key, value),
                None => command.env_remove(key),
            };
        }
    }
}
