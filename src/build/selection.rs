//! Compiler and ambient-flag selection for package builds.
//!
//! The selection is resolved once per request and used for the fingerprint, the
//! build invocation and the build metadata, so the three cannot disagree. No
//! shell is involved in resolving or running a compiler.
//!
//! How compilers are named on a build system's command line, and what a
//! configured build tree says it used, belong to the build system adapters in
//! [`super::systems`].

use super::BuildError;
use super::metadata::{BuildConfiguration, SelectedCompiler, SelectedToolchain};
use super::sandbox::Policy;
use super::target::{TargetCompiler, TargetToolchain};
use crate::project::manifest::ProjectLanguage;
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

/// Environment variables build systems initialize compiler and linker flags from.
pub(super) const FLAG_VARIABLES: [&str; 3] = ["CFLAGS", "CXXFLAGS", "LDFLAGS"];

/// Inherited paths that decide what `find_package`, `find_library` and
/// pkg-config discover.
pub(crate) const SEARCH_PATH_VARIABLES: [&str; 2] = ["CMAKE_PREFIX_PATH", "PKG_CONFIG_PATH"];

/// Replaces the process environment for compiler selection, when set.
pub(crate) type AmbientEnv = BTreeMap<OsString, OsString>;

struct Language {
    env_var: &'static str,
    default: &'static str,
    /// Tried in this order, only when the default is unavailable.
    fallbacks: [&'static str; 2],
}

const C: Language = Language {
    env_var: "CC",
    default: "gcc",
    fallbacks: ["cc", "clang"],
};

const CXX: Language = Language {
    env_var: "CXX",
    default: "g++",
    fallbacks: ["c++", "clang++"],
};

/// What the build system's own options say about the toolchain. They take
/// precedence over everything Crux would otherwise select.
pub(crate) struct CompilerDeclarations<'a> {
    /// The option naming the C compiler and its value, when the options set it.
    pub c: Option<(&'static str, &'a str)>,
    /// As `c`, for C++.
    pub cxx: Option<(&'static str, &'a str)>,
    /// Environment variable naming a toolchain file.
    pub toolchain_file_variable: Option<&'static str>,
    /// The toolchain file the options themselves name.
    pub declared_toolchain_file: Option<&'a str>,
}

/// The compiler chosen for one language.
#[derive(Debug, Default)]
pub(crate) struct CompilerChoice {
    pub compiler: Option<SelectedCompiler>,
    /// First line of the compiler's `--version` output.
    pub version: Option<String>,
    /// Whether the fingerprint must name this compiler explicitly, because the
    /// pre-existing fingerprint bytes would not identify it.
    identify: bool,
    /// Whether Crux must name the compiler to the build system itself.
    pub pass: bool,
}

/// Everything about the toolchain environment that one build depends on.
#[derive(Debug)]
pub(crate) struct ToolchainSelection {
    pub c: CompilerChoice,
    pub cxx: CompilerChoice,
    /// `CFLAGS`, `CXXFLAGS` and `LDFLAGS` that come from the ambient
    /// environment (`extra_env` values are fingerprinted separately).
    flags: BTreeMap<&'static str, Option<OsString>>,
    /// The effective [`SEARCH_PATH_VARIABLES`] before Crux adds anything, and
    /// whether each is already fingerprinted as part of `extra_env`.
    search_paths: BTreeMap<&'static str, (Option<OsString>, bool)>,
    /// A toolchain file may choose the compilers itself.
    toolchain_file: Option<OsString>,
    toolchain_file_variable: Option<&'static str>,
    ambient: Option<AmbientEnv>,
    /// The target, when the compilers come from one instead of this machine.
    target: Option<Arc<TargetToolchain>>,
}

impl ToolchainSelection {
    pub(crate) fn resolve(
        config: &BuildConfiguration,
        engine_c: Option<&Path>,
        engine_cxx: Option<&Path>,
        ambient: Option<&AmbientEnv>,
        declared: &CompilerDeclarations<'_>,
    ) -> Result<Self, BuildError> {
        let lookup = |key: &str| -> Option<OsString> {
            if let Some(value) = config.extra_env.get(key) {
                return Some(value.into());
            }
            match ambient {
                Some(env) => env.get(OsStr::new(key)).cloned(),
                None => std::env::var_os(key),
            }
        };
        let path_var = lookup("PATH");
        let toolchain_file = declared
            .declared_toolchain_file
            .map(OsString::from)
            .or_else(|| declared.toolchain_file_variable.and_then(lookup))
            .filter(|v| !v.is_empty());

        let choose = |language: &Language,
                      definition: Option<(&'static str, &str)>,
                      explicit: Option<&PathBuf>,
                      engine: Option<&Path>| {
            choose_compiler(
                language,
                definition,
                explicit.map(PathBuf::as_path),
                engine,
                lookup(language.env_var),
                path_var.as_deref(),
                toolchain_file.is_some(),
            )
        };
        let c = choose(&C, declared.c, config.c_compiler.as_ref(), engine_c)?;
        let cxx = choose(&CXX, declared.cxx, config.cxx_compiler.as_ref(), engine_cxx)?;

        let flags = FLAG_VARIABLES
            .into_iter()
            .filter(|key| !config.extra_env.contains_key(*key))
            .map(|key| (key, lookup(key)))
            .collect();

        let search_paths = SEARCH_PATH_VARIABLES
            .into_iter()
            .map(|key| (key, (lookup(key), config.extra_env.contains_key(key))))
            .collect();

        Ok(Self {
            c,
            cxx,
            flags,
            search_paths,
            toolchain_file,
            toolchain_file_variable: declared.toolchain_file_variable,
            ambient: ambient.cloned(),
            target: None,
        })
    }

    /// The selection for a target: its compilers, and nothing from the
    /// environment.
    pub(crate) fn for_target(target: Arc<TargetToolchain>) -> Self {
        let choice = |compiler: &TargetCompiler| CompilerChoice {
            compiler: Some(SelectedCompiler {
                path: compiler.path.clone(),
                args: compiler.args.clone(),
            }),
            version: Some(compiler.version_line().to_string()),
            // Covered by the target's own fingerprint fields.
            identify: false,
            // Named by the generated toolchain file.
            pass: false,
        };
        Self {
            c: choice(&target.c),
            cxx: choice(&target.cxx),
            flags: FLAG_VARIABLES.into_iter().map(|key| (key, None)).collect(),
            search_paths: SEARCH_PATH_VARIABLES
                .into_iter()
                .map(|key| (key, (None, false)))
                .collect(),
            toolchain_file: None,
            toolchain_file_variable: None,
            ambient: None,
            target: Some(target),
        }
    }

    /// Fingerprint inputs of the target for a build of `package`; empty for a
    /// host build.
    pub(crate) fn target_fields(&self, package: &str) -> Vec<(&'static str, Vec<u8>)> {
        self.target
            .as_ref()
            .map(|target| target.fingerprint_fields(Some(package)))
            .unwrap_or_default()
    }

    /// The value of a search path variable the build inherits.
    pub(crate) fn search_path(&self, key: &str) -> Option<&OsString> {
        self.search_paths.get(key)?.0.as_ref()
    }

    /// Every selected compiler, default or not, with its arguments and target.
    pub(crate) fn compiler_identity(&self) -> Vec<(&'static str, Vec<u8>)> {
        let mut fields = Vec::new();
        for (path_label, arg_label, target_label, choice) in [
            ("c.path", "c.arg", "c.target", &self.c),
            ("cxx.path", "cxx.arg", "cxx.target", &self.cxx),
        ] {
            let Some(compiler) = &choice.compiler else {
                continue;
            };
            fields.push((
                path_label,
                compiler.path.as_os_str().as_encoded_bytes().to_vec(),
            ));
            for arg in &compiler.args {
                fields.push((arg_label, arg.as_bytes().to_vec()));
            }
            let target = Command::new(&compiler.path)
                .args(&compiler.args)
                .arg("-dumpmachine")
                .output()
                .ok()
                .filter(|output| output.status.success());
            if let Some(output) = target {
                fields.push((target_label, output.stdout.trim_ascii().to_vec()));
            }
        }
        fields
    }

    /// Bytes appended to the build fingerprint. Empty for a clean environment
    /// using the default compilers, which keeps existing fingerprints.
    pub(crate) fn fingerprint_fields(&self) -> Vec<(&'static str, &[u8])> {
        let mut fields = Vec::new();
        for (path_label, arg_label, choice) in [
            ("c.path", "c.arg", &self.c),
            ("cxx.path", "cxx.arg", &self.cxx),
        ] {
            if let Some(compiler) = choice.compiler.as_ref().filter(|_| choice.identify) {
                fields.push((path_label, compiler.path.as_os_str().as_encoded_bytes()));
                for arg in &compiler.args {
                    fields.push((arg_label, arg.as_bytes()));
                }
            }
        }
        for (key, value) in &self.flags {
            if let Some(value) = value {
                fields.push((key, value.as_encoded_bytes()));
            }
        }
        // Unset adds nothing; an empty value adds an empty field.
        for (key, (value, in_extra_env)) in &self.search_paths {
            if let Some(value) = value.as_ref().filter(|_| !in_extra_env) {
                fields.push((key, value.as_encoded_bytes()));
            }
        }
        fields
    }

    /// Gives `command` the same flag values that were fingerprinted.
    pub(crate) fn apply_environment(&self, command: &mut Command) {
        if let Some(target) = &self.target {
            TargetToolchain::scrub_environment(command);
            // Hides this machine's packages; dependency directories are added
            // to PKG_CONFIG_PATH afterwards.
            if target.isolated() {
                command.env("PKG_CONFIG_LIBDIR", "");
            }
            return;
        }
        fn set(command: &mut Command, key: &str, value: Option<&OsString>) {
            match value {
                Some(value) => command.env(key, value),
                None => command.env_remove(key),
            };
        }
        for (key, value) in &self.flags {
            set(command, key, value.as_ref());
        }
        for (key, (value, _)) in &self.search_paths {
            set(command, key, value.as_ref());
        }
        if let Some(ambient) = &self.ambient {
            for key in ["CC", "CXX"]
                .into_iter()
                .chain(self.toolchain_file_variable)
            {
                set(command, key, ambient.get(OsStr::new(key)));
            }
            if let Some(path) = ambient.get(OsStr::new("PATH")) {
                set(command, "PATH", Some(path));
            }
        }
    }

    /// What to record in the build metadata.
    pub(crate) fn record(&self) -> SelectedToolchain {
        let used = |choice: &CompilerChoice| {
            choice
                .compiler
                .clone()
                .filter(|_| choice.pass || self.toolchain_file.is_none())
        };
        SelectedToolchain {
            c_compiler: used(&self.c),
            cxx_compiler: used(&self.cxx),
            ambient_flags: self
                .flags
                .iter()
                .filter_map(|(key, value)| {
                    let value = value.as_ref()?.to_string_lossy().into_owned();
                    Some((key.to_string(), value))
                })
                .collect(),
        }
    }

    /// Whether a recorded selection used other compilers than this one.
    pub(crate) fn differs_from(&self, recorded: &SelectedToolchain) -> bool {
        let current = self.record();
        [
            (&recorded.c_compiler, &current.c_compiler),
            (&recorded.cxx_compiler, &current.cxx_compiler),
        ]
        .into_iter()
        .any(|pair| match pair {
            (Some(old), Some(new)) => !same_compiler(old, new),
            _ => false,
        })
    }

    /// Whether the flag variable `key` is captured here and unset.
    pub(crate) fn flag_is_unset(&self, key: &str) -> bool {
        matches!(self.flags.get(key), Some(None))
    }

    /// Whether a toolchain file may choose the compilers.
    pub(crate) fn uses_toolchain_file(&self) -> bool {
        self.toolchain_file.is_some()
    }

    /// Makes what this selection runs and reads visible to a sandboxed step.
    /// `declared_by_package` says the toolchain file is named by the package's
    /// own options, which must not make files of this machine visible.
    pub(crate) fn expose(&self, policy: &mut Policy, source_dir: &Path, declared_by_package: bool) {
        for compiler in [&self.c, &self.cxx]
            .into_iter()
            .filter_map(|choice| choice.compiler.as_ref())
        {
            policy.tool(&compiler.path);
            // `ccache gcc`
            for arg in compiler.args.iter().filter(|a| !a.starts_with('-')) {
                policy.tool(Path::new(arg));
            }
        }
        for (value, _) in self.search_paths.values() {
            if let Some(value) = value {
                policy.search_path(value);
            }
        }
        if let Some(target) = &self.target {
            target.expose(policy);
        }
        if let Some(file) = self
            .toolchain_file
            .as_ref()
            .filter(|_| !declared_by_package)
        {
            let (files, variables) = super::toolchain_file::referenced(file, source_dir);
            for file in files {
                policy.read_only(&file);
            }
            for name in variables {
                policy.inherit(name);
            }
        }
    }

    /// Fingerprint inputs for the contents of the toolchain file in use, a
    /// relative one being looked up in `source_dir`. Empty without one.
    pub(crate) fn toolchain_file_fields(
        &self,
        source_dir: &Path,
        extra_env: &BTreeMap<String, String>,
    ) -> Vec<(&'static str, Vec<u8>)> {
        let Some(file) = &self.toolchain_file else {
            return Vec::new();
        };
        let bases: &[&Path] = if source_dir.as_os_str().is_empty() {
            &[]
        } else {
            &[source_dir]
        };
        super::toolchain_file::fingerprint_fields(file, bases, source_dir, extra_env)
    }
}

/// The compiler for one language of an application build, chosen by the same
/// rules as for a package without overrides. The error names what was tried.
pub(super) fn select_compiler(language: ProjectLanguage) -> Result<SelectedCompiler, String> {
    let language = match language {
        ProjectLanguage::C => C,
        ProjectLanguage::Cpp => CXX,
        ProjectLanguage::Other => return Err("none (not a C or C++ project)".to_string()),
    };
    let env_value = std::env::var_os(language.env_var);
    let requested = env_value
        .as_ref()
        .map(|value| value.to_string_lossy().trim().to_string())
        .filter(|value| !value.is_empty());
    let path_var = std::env::var_os("PATH");
    choose_compiler(
        &language,
        None,
        None,
        None,
        env_value,
        path_var.as_deref(),
        false,
    )
    .ok()
    .and_then(|choice| choice.compiler)
    .ok_or_else(|| match requested {
        Some(value) => format!("{}={value}", language.env_var),
        None => format!("{}, {}", language.default, language.fallbacks.join(", ")),
    })
}

fn choose_compiler(
    language: &Language,
    definition: Option<(&'static str, &str)>,
    explicit: Option<&Path>,
    engine: Option<&Path>,
    env_value: Option<OsString>,
    path_var: Option<&OsStr>,
    toolchain_file: bool,
) -> Result<CompilerChoice, BuildError> {
    let default = find_program(Path::new(language.default), path_var)
        .and_then(|path| inspect(path, Vec::new()));
    let choice =
        |(compiler, version): (SelectedCompiler, String), verbatim: Option<&OsStr>, pass: bool| {
            let is_default = default.as_ref().is_some_and(|(d, _)| *d == compiler);
            let already_hashed = compiler.args.is_empty()
                && verbatim.is_some_and(|raw| raw == compiler.path.as_os_str());
            CompilerChoice {
                identify: !is_default && !already_hashed,
                compiler: Some(compiler),
                version: Some(version),
                pass,
            }
        };
    let required = |program: &Path, args: Vec<String>, origin: String| {
        find_program(program, path_var)
            .and_then(|path| inspect(path, args))
            .ok_or_else(|| {
                BuildError::ToolchainDetectionFailed(format!(
                    "compiler specified by {origin} was not found, is not executable, \
                     or failed to run '--version'"
                ))
            })
    };

    // 1. A definition in the build system's options wins inside it, so it wins here.
    if let Some((option, value)) = definition {
        let mut parts = value.split(';').map(str::to_string);
        let program = parts.next().unwrap_or_default();
        let origin = format!("CMake argument {option}='{value}'");
        let found = required(Path::new(&program), parts.collect(), origin)?;
        return Ok(choice(found, Some(OsStr::new(&program)), false));
    }

    // 2. Explicit Crux override.
    if let Some(path) = explicit.or(engine) {
        let origin = format!("the Crux compiler override '{}'", path.display());
        let found = required(path, Vec::new(), origin)?;
        return Ok(choice(found, explicit.map(Path::as_os_str), true));
    }

    // 3. CC / CXX. The whole value may be a path with spaces; otherwise it is a
    //    program followed by arguments, split on whitespace as CMake accepts.
    if let Some(raw) = env_value {
        let text = raw.to_string_lossy();
        let text = text.trim();
        if !text.is_empty() {
            let origin = format!("{}='{text}'", language.env_var);
            let (program, args) = if find_program(Path::new(&raw), path_var).is_some() {
                (PathBuf::from(&raw), Vec::new())
            } else {
                let mut words = text.split_whitespace();
                let program = PathBuf::from(words.next().unwrap_or_default());
                (program, words.map(str::to_string).collect())
            };
            let found = required(&program, args, origin)?;
            return Ok(choice(found, None, !toolchain_file));
        }
    }

    // 4. GCC, then the fallbacks. With none, CMake is left to search on its own.
    let found = default.clone().or_else(|| {
        language.fallbacks.iter().find_map(|name| {
            find_program(Path::new(name), path_var).and_then(|path| inspect(path, Vec::new()))
        })
    });
    Ok(match found {
        Some(found) => choice(found, None, !toolchain_file),
        None => CompilerChoice::default(),
    })
}

/// Resolves `program` to an absolute executable path, without following
/// symlinks (a wrapper such as ccache dispatches on the name it is run by).
fn find_program(program: &Path, path_var: Option<&OsStr>) -> Option<PathBuf> {
    let candidate = if program.components().count() > 1 || program.is_absolute() {
        Some(program.to_path_buf()).filter(|p| is_executable(p))
    } else if program.as_os_str().is_empty() {
        None
    } else {
        std::env::split_paths(path_var?)
            .map(|dir| dir.join(program))
            .find(|p| is_executable(p))
    };
    std::path::absolute(candidate?).ok()
}

fn is_executable(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

fn inspect(path: PathBuf, args: Vec<String>) -> Option<(SelectedCompiler, String)> {
    let output = Command::new(&path)
        .args(&args)
        .arg("--version")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let version = String::from_utf8_lossy(&output.stdout)
        .lines()
        .next()?
        .trim()
        .to_string();
    Some((SelectedCompiler { path, args }, version))
}

/// Whether two selections run the same compiler: the same path and arguments,
/// or aliases of one binary (such as `cc` and `gcc`) reporting the same
/// version after the program name.
pub(crate) fn same_compiler(a: &SelectedCompiler, b: &SelectedCompiler) -> bool {
    if a.args != b.args {
        return false;
    }
    if a.path == b.path {
        return true;
    }
    let release = |c: &SelectedCompiler| {
        let (_, version) = inspect(c.path.clone(), c.args.clone())?;
        let release = version.split_once(' ').map(|(_, rest)| rest.to_string());
        Some((fs::canonicalize(&c.path).ok()?, release.unwrap_or(version)))
    };
    matches!((release(a), release(b)), (Some(a), Some(b)) if a == b)
}
