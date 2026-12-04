//! `[target.<name>]`: explicit compilation targets of an application.
//!
//! A target's compiler, flags and sysroot apply to the application and every
//! dependency. `[target.<name>.build]` and `[target.<name>.run]` apply to the
//! application only and *replace* `[build]` and `[run]`; nothing is inherited.
//! `[target.<name>.packages.<pkg>]` adds CMake options to one dependency.
//!
//! This is plain data: toolchain resolution is in `build::target`.

use super::build_settings::{BuildSettings, RawBuildSettings};
use super::commands::{ProjectCommands, RawRunSettings};
use serde::Deserialize;
use std::collections::BTreeMap;

/// The name that stands for a build without `--target`.
const RESERVED_NAME: &str = "host";

/// Raw `[target.<name>]` table.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawTarget {
    triple: String,
    system: String,
    processor: String,
    c: Vec<String>,
    cxx: Vec<String>,
    #[serde(default)]
    ar: Option<String>,
    #[serde(default)]
    ranlib: Option<String>,
    #[serde(default)]
    sysroot: Option<String>,
    #[serde(default)]
    c_flags: Vec<String>,
    #[serde(default)]
    cxx_flags: Vec<String>,
    #[serde(default)]
    linker_flags: Vec<String>,
    #[serde(default)]
    build: Option<RawBuildSettings>,
    #[serde(default)]
    run: Option<RawRunSettings>,
    #[serde(default)]
    packages: BTreeMap<String, RawPackageOverride>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPackageOverride {
    cmake_args: Vec<String>,
}

/// The operating system a target is built for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TargetSystem {
    Linux,
    /// Bare metal.
    None,
}

impl TargetSystem {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Linux => "linux",
            Self::None => "none",
        }
    }
}

/// One validated target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TargetConfig {
    pub name: String,
    pub triple: String,
    pub system: TargetSystem,
    pub processor: String,
    /// The C compiler: a program followed by fixed arguments.
    pub c: Vec<String>,
    pub cxx: Vec<String>,
    pub ar: Option<String>,
    pub ranlib: Option<String>,
    pub sysroot: Option<String>,
    pub c_flags: Vec<String>,
    pub cxx_flags: Vec<String>,
    pub linker_flags: Vec<String>,
    /// Application settings, in place of `[build]`.
    pub build: BuildSettings,
    /// Application commands, in place of those in `[build]` and `[run]`.
    pub commands: ProjectCommands,
    /// Extra CMake options by package name, in declared order.
    pub packages: BTreeMap<String, Vec<String>>,
}

/// CMake variables that decide the toolchain or what it finds. A package
/// definition setting one would silently change the target ABI.
pub(crate) fn is_toolchain_variable(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("CMAKE_") else {
        return false;
    };
    rest.contains("COMPILER")
        || rest.contains("_FLAGS")
        || rest.starts_with("SYSTEM_")
        || rest.starts_with("SYSROOT")
        || rest.starts_with("FIND_")
        || rest.starts_with("TRY_COMPILE_")
        || rest.starts_with("LINKER")
        || rest.starts_with("CROSSCOMPILING")
        || ["TOOLCHAIN_FILE", "AR", "RANLIB"].contains(&rest)
}

/// [`is_toolchain_variable`], plus what Crux itself sets for every package.
fn is_managed_variable(name: &str) -> bool {
    is_toolchain_variable(name)
        || name.starts_with("CMAKE_INSTALL_")
        || name.starts_with("CMAKE_PROJECT_")
        || ["CMAKE_BUILD_TYPE", "CMAKE_PREFIX_PATH", "CMAKE_MODULE_PATH"].contains(&name)
}

/// The variable a `-D<name>[:TYPE]=value` argument defines.
pub(crate) fn defined_variable(argument: &str) -> Option<&str> {
    let (name, _) = argument.strip_prefix("-D")?.trim_start().split_once('=')?;
    let name = name.split(':').next()?;
    let valid = !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_.+-".contains(c));
    valid.then_some(name)
}

/// Options that would override `triple` or `sysroot`.
fn overrides_target(argument: &str) -> bool {
    ["--target", "-target", "--sysroot", "-isysroot"]
        .iter()
        .any(|option| {
            argument == *option
                || argument
                    .strip_prefix(option)
                    .is_some_and(|rest| rest.starts_with('='))
        })
}

/// Target flags are written into the build system's own flag strings, so each
/// one must mean the same to CMake, Make, Ninja and a shell.
fn validate_flag(key: &str, flag: &str) -> Result<(), String> {
    let problem = if flag.is_empty() {
        "is empty"
    } else if flag
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || "\"'\\$;".contains(c))
    {
        "contains whitespace, a quote, a backslash, '$' or ';'; write each argument as its own entry"
    } else if overrides_target(flag) {
        "is not allowed; use the 'triple' and 'sysroot' keys"
    } else {
        return Ok(());
    };
    Err(format!("{key}: entry {flag:?} {problem}"))
}

fn validate_compiler(key: &str, command: &[String]) -> Result<(), String> {
    if command.first().is_none_or(|program| program.is_empty()) {
        return Err(format!(
            "{key} must be a non-empty array starting with a compiler, such as [\"ccache\", \"gcc\"]"
        ));
    }
    if command
        .iter()
        .any(|word| word.chars().any(|c| c.is_control() || c == ';'))
    {
        return Err(format!(
            "{key} contains a control character or ';', which CMake cannot represent"
        ));
    }
    command[1..]
        .iter()
        .try_for_each(|argument| validate_flag(key, argument))
}

fn is_word(value: &str) -> bool {
    !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c))
}

impl TargetConfig {
    pub(crate) fn from_raw(name: &str, raw: RawTarget) -> Result<Self, String> {
        let table = format!("[target.{name}]");
        let valid_name = name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
            && name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-');
        if !valid_name || name == RESERVED_NAME {
            return Err(format!(
                "invalid target name '{name}': use lowercase letters, digits, '-' and '_', \
                 starting with a letter or digit ('{RESERVED_NAME}' is reserved)"
            ));
        }
        for (key, value) in [("triple", &raw.triple), ("processor", &raw.processor)] {
            if !is_word(value) {
                return Err(format!(
                    "{table} {key} must be a single word of letters, digits, '_', '.' and '-'"
                ));
            }
        }
        let system = match raw.system.as_str() {
            "linux" => TargetSystem::Linux,
            "none" => TargetSystem::None,
            other => {
                return Err(format!(
                    "{table} system '{other}' is not supported; use \"linux\" or \"none\" (bare metal)"
                ));
            }
        };
        validate_compiler(&format!("{table} c"), &raw.c)?;
        validate_compiler(&format!("{table} cxx"), &raw.cxx)?;
        for (key, value) in [
            ("ar", &raw.ar),
            ("ranlib", &raw.ranlib),
            ("sysroot", &raw.sysroot),
        ] {
            if value.as_ref().is_some_and(|value| {
                value.is_empty() || value.chars().any(|c| c.is_control() || c == ';')
            }) {
                return Err(format!("{table} {key} is not a usable path"));
            }
        }
        for (key, flags) in [
            ("c_flags", &raw.c_flags),
            ("cxx_flags", &raw.cxx_flags),
            ("linker_flags", &raw.linker_flags),
        ] {
            let key = format!("{table} {key}");
            flags
                .iter()
                .try_for_each(|flag| validate_flag(&key, flag))?;
        }

        let linker_script = raw.build.as_ref().and_then(|b| b.linker_script.clone());
        let post_build = raw.build.as_ref().and_then(|b| b.post_build.clone());
        let build = match raw.build {
            Some(build) => BuildSettings::from_raw(build)
                .map_err(|err| format!("[target.{name}.build]: {err}"))?,
            None => BuildSettings::default(),
        };
        let commands = ProjectCommands::new(linker_script, post_build.unwrap_or_default(), raw.run)
            .map_err(|err| format!("[target.{name}]: {err}"))?;

        let mut packages = BTreeMap::new();
        for (package, entry) in raw.packages {
            let table = format!("[target.{name}.packages.{package}]");
            for argument in &entry.cmake_args {
                let Some(variable) =
                    defined_variable(argument).filter(|_| !argument.chars().any(char::is_control))
                else {
                    return Err(format!(
                        "{table} cmake_args: '{argument}' is not of the form '-DNAME=value'"
                    ));
                };
                if is_managed_variable(variable) {
                    return Err(format!(
                        "{table} cmake_args: '{variable}' is managed by Crux and cannot be set \
                         per package"
                    ));
                }
            }
            packages.insert(package, entry.cmake_args);
        }

        Ok(Self {
            name: name.to_string(),
            triple: raw.triple,
            system,
            processor: raw.processor,
            c: raw.c,
            cxx: raw.cxx,
            ar: raw.ar,
            ranlib: raw.ranlib,
            sysroot: raw.sysroot,
            c_flags: raw.c_flags,
            cxx_flags: raw.cxx_flags,
            linker_flags: raw.linker_flags,
            build,
            commands,
            packages,
        })
    }
}

#[cfg(test)]
mod tests {
    use crate::project::manifest::{Manifest, load_targets_from_str};

    const PROJECT: &str = "[project]\nname = \"demo\"\nversion = \"0.1.0\"\nlanguage = \"cpp\"\n";

    fn target(extra: &str) -> String {
        format!(
            "{PROJECT}\n[target.board]\ntriple = \"x-none-elf\"\nsystem = \"none\"\n\
             processor = \"x\"\nc = [\"x-gcc\"]\ncxx = [\"ccache\", \"x-g++\"]\n{extra}"
        )
    }

    fn error(text: &str) -> String {
        Manifest::from_toml_str(text).unwrap_err().to_string()
    }

    #[test]
    fn target_application_settings_replace_the_host_ones() {
        let text = target(
            "c_flags = [\"-ffreestanding\"]\n\n[target.board.build]\nlinker_script = \"board.ld\"\n\n\
             [target.board.packages.leaf]\ncmake_args = [\"-DLEAF_TESTS=OFF\"]\n\n\
             [build]\ncxx_flags = [\"-Wall\"]\nlinker_script = \"host.ld\"\n\n[run]\ncommand = [\"host-run\"]\n",
        );
        let targets = load_targets_from_str(&text).unwrap();
        let board = &targets["board"];
        assert_eq!(board.cxx, ["ccache", "x-g++"]);
        assert!(board.build.cxx_flags.is_empty());
        assert_eq!(board.commands.linker_script.as_deref(), Some("board.ld"));
        assert_eq!(board.commands.run, None);
        assert_eq!(board.packages["leaf"], ["-DLEAF_TESTS=OFF"]);

        // The host configuration is what it would be without the target.
        let manifest = Manifest::from_toml_str(&text).unwrap();
        assert_eq!(manifest.build.cxx_flags, ["-Wall"]);
    }

    #[test]
    fn invalid_targets_are_rejected() {
        for (extra, expected) in [
            ("c_flags = [\"-I dir\"]\n", "whitespace"),
            ("c_flags = [\"-DX=$HOME\"]\n", "'$'"),
            ("cxx_flags = [\"--target=other\"]\n", "'triple'"),
            ("linker_flags = [\"--sysroot=/x\"]\n", "'sysroot'"),
            ("endian = \"little\"\n", "unknown field"),
            (
                "[target.board.packages.leaf]\ncmake_args = [\"-DCMAKE_C_FLAGS=-O0\"]\n",
                "managed by Crux",
            ),
            (
                "[target.board.packages.leaf]\ncmake_args = [\"-DCMAKE_CXX_COMPILER:FILEPATH=g++\"]\n",
                "managed by Crux",
            ),
            (
                "[target.board.packages.leaf]\ncmake_args = [\"-DCMAKE_INSTALL_PREFIX=/x\"]\n",
                "managed by Crux",
            ),
            (
                "[target.board.packages.leaf]\ncmake_args = [\"-C\"]\n",
                "-DNAME=value",
            ),
            (
                "[target.board.packages.leaf]\nmeson_args = [\"-Dx=y\"]\n",
                "unknown field",
            ),
        ] {
            let message = error(&target(extra));
            assert!(message.contains(expected), "{extra}: {message}");
        }
        for (from, to, expected) in [
            ("[target.board]", "[target.host]", "reserved"),
            ("[target.board]", "[target.Board]", "lowercase"),
            ("system = \"none\"", "system = \"windows\"", "not supported"),
            ("c = [\"x-gcc\"]", "c = []", "non-empty"),
            ("c = [\"x-gcc\"]", "c = \"x-gcc\"", "invalid type"),
            ("triple = \"x-none-elf\"\n", "", "missing field `triple`"),
        ] {
            let message = error(&target("").replace(from, to));
            assert!(message.contains(expected), "{to}: {message}");
        }
    }

    #[test]
    fn targets_require_a_project_manifest() {
        let text = target("").replace("[project]", "[package]");
        let text = text.replace("language = \"cpp\"\n", "");
        assert!(error(&text).contains("only supported in [project]"));
    }
}
