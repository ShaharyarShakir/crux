//! Resolution of a `[target.<name>]` into the tools one build runs.
//!
//! With a target selected, compilers and flags come from the manifest only. The
//! environment variables that would otherwise change them or what is found are
//! removed from every build command.
//!
//! The resolved toolchain is used for the generated CMake toolchain file, the
//! fingerprints and the compiler probes, so they cannot disagree. Its state
//! (builds and installations) lives apart from the host's.

use super::BuildError;
use super::sandbox::Policy;
use super::toolchain::find_in_path;
use crate::project::manifest::ProjectLanguage;
use crate::project::targets::{TargetConfig, TargetSystem};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Environment variables that never reach a target build.
pub(crate) const IGNORED_VARIABLES: [&str; 19] = [
    "CC",
    "CXX",
    "ASM",
    "CFLAGS",
    "CXXFLAGS",
    "ASMFLAGS",
    "CPPFLAGS",
    "LDFLAGS",
    "CPATH",
    "C_INCLUDE_PATH",
    "CPLUS_INCLUDE_PATH",
    "LIBRARY_PATH",
    "CMAKE_TOOLCHAIN_FILE",
    "CMAKE_PREFIX_PATH",
    "CMAKE_INCLUDE_PATH",
    "CMAKE_LIBRARY_PATH",
    "CMAKE_PROGRAM_PATH",
    "PKG_CONFIG_PATH",
    "PKG_CONFIG_LIBDIR",
];

/// Also removed, but too commonly absent to be worth reporting.
const REMOVED_PKG_CONFIG_SYSROOT: &str = "PKG_CONFIG_SYSROOT_DIR";

/// Versions the generated toolchain file and the fingerprint encoding.
const FORMAT: &str = "crux-target-v1";

/// A compiler of a target and what it reports about itself.
#[derive(Debug, Clone)]
pub(crate) struct TargetCompiler {
    pub path: PathBuf,
    pub args: Vec<String>,
    /// Complete `--version` output.
    version: String,
    /// `-dumpmachine`, with the Clang target applied.
    pub machine: String,
    pub is_clang: bool,
}

impl TargetCompiler {
    pub(crate) fn version_line(&self) -> &str {
        self.version.lines().next().unwrap_or_default().trim()
    }
}

/// `ar` or `ranlib`.
#[derive(Debug, Clone)]
struct Tool {
    path: PathBuf,
    version: String,
}

/// A fully resolved target.
#[derive(Debug, Clone)]
pub(crate) struct TargetToolchain {
    pub config: TargetConfig,
    pub c: TargetCompiler,
    pub cxx: TargetCompiler,
    ar: Tool,
    ranlib: Tool,
    sysroot: Option<PathBuf>,
}

/// Where the builds and installations of a project live: `.crux` for the host,
/// `.crux/targets/<name>` for a target.
pub(crate) fn state_dir(project_dir: &Path, target: Option<&TargetToolchain>) -> PathBuf {
    let host = project_dir.join(".crux");
    match target {
        Some(target) => host.join("targets").join(&target.config.name),
        None => host,
    }
}

fn error(target: &str, key: &str, problem: impl std::fmt::Display) -> BuildError {
    BuildError::ToolchainDetectionFailed(format!("[target.{target}] {key}: {problem}"))
}

/// A program named in the manifest: a path is relative to the project, a bare
/// name is looked up on `PATH`.
fn locate(project_root: &Path, program: &str) -> Option<PathBuf> {
    let program = Path::new(program);
    let found = if program.components().count() > 1 {
        find_in_path(&project_root.join(program))
    } else {
        find_in_path(program)
    };
    std::path::absolute(found?).ok()
}

/// The standard output of a successful run.
fn query(path: &Path, args: &[String], extra: &[&str]) -> Result<String, String> {
    let output = Command::new(path)
        .args(args)
        .args(extra)
        .output()
        .map_err(|err| format!("failed to run '{}': {err}", path.display()))?;
    if !output.status.success() {
        return Err(format!(
            "'{} {}' failed with {}: {}",
            path.display(),
            extra.join(" "),
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn resolve_compiler(
    project_root: &Path,
    config: &TargetConfig,
    key: &str,
    command: &[String],
) -> Result<TargetCompiler, BuildError> {
    let fail = |problem: String| error(&config.name, key, problem);
    let program = command.first().map(String::as_str).unwrap_or_default();
    let path = locate(project_root, program)
        .ok_or_else(|| fail(format!("compiler '{program}' was not found")))?;
    let args = command[1..].to_vec();
    let version = query(&path, &args, &["--version"]).map_err(fail)?;
    let is_clang = version.to_ascii_lowercase().contains("clang");

    let target_option = format!("--target={}", config.triple);
    let machine_query: &[&str] = if is_clang {
        &[&target_option, "-dumpmachine"]
    } else {
        &["-dumpmachine"]
    };
    let machine = query(&path, &args, machine_query).map_err(fail)?;
    // Clang rewrites triples (`arm-none-eabi` becomes `arm-unknown-none-eabi`)
    // and is told the target explicitly. Other compilers have one built in.
    if !is_clang && machine != config.triple {
        return Err(fail(format!(
            "'{program}' builds for '{machine}', not for triple '{}'",
            config.triple
        )));
    }
    Ok(TargetCompiler {
        path,
        args,
        version,
        machine,
        is_clang,
    })
}

fn resolve_tool(
    project_root: &Path,
    config: &TargetConfig,
    compiler: &TargetCompiler,
    key: &str,
    declared: Option<&str>,
) -> Result<Tool, BuildError> {
    let fail = |problem: String| error(&config.name, key, problem);
    let program = match declared {
        Some(program) => program.to_string(),
        None => query(
            &compiler.path,
            &compiler.args,
            &[&format!("-print-prog-name={key}")],
        )
        .map_err(fail)?,
    };
    let path = locate(project_root, &program).ok_or_else(|| {
        fail(format!(
            "'{program}' was not found; set '{key}' in the target"
        ))
    })?;
    let version = query(&path, &[], &["--version"]).unwrap_or_default();
    Ok(Tool { path, version })
}

/// A CMake quoted argument holding exactly `value`.
fn cmake_string(value: &str) -> String {
    let mut quoted = String::from("\"");
    for ch in value.chars() {
        if matches!(ch, '\\' | '"' | '$') {
            quoted.push('\\');
        }
        quoted.push(ch);
    }
    quoted.push('"');
    quoted
}

impl TargetToolchain {
    /// Finds and inspects the tools `config` names.
    pub(crate) fn resolve(project_root: &Path, config: TargetConfig) -> Result<Self, BuildError> {
        let c = resolve_compiler(project_root, &config, "c", &config.c)?;
        let cxx = resolve_compiler(project_root, &config, "cxx", &config.cxx)?;
        let ar = resolve_tool(project_root, &config, &c, "ar", config.ar.as_deref())?;
        let ranlib = resolve_tool(
            project_root,
            &config,
            &c,
            "ranlib",
            config.ranlib.as_deref(),
        )?;
        let sysroot = match &config.sysroot {
            Some(declared) => {
                let path = std::path::absolute(project_root.join(declared))?;
                if !path.is_dir() {
                    return Err(error(
                        &config.name,
                        "sysroot",
                        format!("'{}' is not a directory", path.display()),
                    ));
                }
                Some(path)
            }
            None => None,
        };
        Ok(Self {
            config,
            c,
            cxx,
            ar,
            ranlib,
            sysroot,
        })
    }

    /// Whether this machine's headers, libraries and packages must not be seen.
    pub(crate) fn isolated(&self) -> bool {
        self.config.system == TargetSystem::None || self.sysroot.is_some()
    }

    /// Whether a built executable can be started directly.
    pub(crate) fn runs_on_host(&self) -> bool {
        self.config.system == TargetSystem::Linux
            && std::env::consts::OS == "linux"
            && self.config.processor == std::env::consts::ARCH
    }

    pub(crate) fn compiler(&self, language: ProjectLanguage) -> &TargetCompiler {
        match language {
            ProjectLanguage::C => &self.c,
            _ => &self.cxx,
        }
    }

    /// Every argument a direct compiler invocation needs to compile for the
    /// target, as the generated toolchain file would pass them.
    pub(crate) fn compile_arguments(&self, language: ProjectLanguage) -> Vec<String> {
        let compiler = self.compiler(language);
        let mut args = compiler.args.clone();
        if compiler.is_clang {
            args.push(format!("--target={}", self.config.triple));
        }
        if let Some(sysroot) = &self.sysroot {
            args.push(format!("--sysroot={}", sysroot.display()));
        }
        args.extend(match language {
            ProjectLanguage::C => self.config.c_flags.clone(),
            _ => self.config.cxx_flags.clone(),
        });
        args
    }

    /// The CMake options declared for one dependency.
    pub(crate) fn package_args(&self, package: &str) -> &[String] {
        self.config
            .packages
            .get(package)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    /// Makes the target's tools and sysroot visible to a sandboxed step.
    pub(crate) fn expose(&self, policy: &mut Policy) {
        for path in [
            &self.c.path,
            &self.cxx.path,
            &self.ar.path,
            &self.ranlib.path,
        ] {
            policy.tool(path);
        }
        if let Some(sysroot) = &self.sysroot {
            policy.read_only(sysroot);
        }
    }

    /// Removes the variables a target build must not inherit.
    pub(crate) fn scrub_environment(command: &mut Command) {
        for key in IGNORED_VARIABLES
            .into_iter()
            .chain([REMOVED_PKG_CONFIG_SYSROOT])
        {
            command.env_remove(key);
        }
    }

    /// The ignored variables that are set, to tell the user.
    pub(crate) fn ignored_variables_in_use() -> Vec<&'static str> {
        IGNORED_VARIABLES
            .into_iter()
            .filter(|key| std::env::var_os(key).is_some_and(|value| !value.is_empty()))
            .collect()
    }

    /// Labelled fingerprint inputs: every effective setting of the target, and
    /// the options of `package` when this is a package build.
    pub(crate) fn fingerprint_fields(&self, package: Option<&str>) -> Vec<(&'static str, Vec<u8>)> {
        fn text(value: &str) -> Vec<u8> {
            value.as_bytes().to_vec()
        }
        fn path(value: &Path) -> Vec<u8> {
            value.as_os_str().as_encoded_bytes().to_vec()
        }
        let config = &self.config;
        let mut fields = vec![
            ("target.format", text(FORMAT)),
            ("target.name", text(&config.name)),
            ("target.triple", text(&config.triple)),
            ("target.system", text(config.system.name())),
            ("target.processor", text(&config.processor)),
        ];
        for (language, compiler) in [("target.c", &self.c), ("target.cxx", &self.cxx)] {
            fields.push((language, path(&compiler.path)));
            for arg in &compiler.args {
                fields.push(("target.compiler.arg", text(arg)));
            }
            fields.push(("target.compiler.version", text(&compiler.version)));
            fields.push(("target.compiler.machine", text(&compiler.machine)));
        }
        for (label, tool) in [("target.ar", &self.ar), ("target.ranlib", &self.ranlib)] {
            fields.push((label, path(&tool.path)));
            fields.push(("target.tool.version", text(&tool.version)));
        }
        if let Some(sysroot) = &self.sysroot {
            fields.push(("target.sysroot", path(sysroot)));
        }
        for (label, flags) in [
            ("target.c_flag", &config.c_flags),
            ("target.cxx_flag", &config.cxx_flags),
            ("target.linker_flag", &config.linker_flags),
        ] {
            fields.extend(flags.iter().map(|flag| (label, text(flag))));
        }
        if let Some(package) = package {
            fields.extend(
                self.package_args(package)
                    .iter()
                    .map(|arg| ("target.cmake_arg", text(arg))),
            );
        }
        fields
    }

    /// The CMake toolchain file describing this target.
    pub(crate) fn toolchain_file(&self) -> Result<String, BuildError> {
        let config = &self.config;
        let utf8 = |path: &Path| {
            path.to_str()
                .filter(|text| !text.contains(';') && !text.chars().any(char::is_control))
                .map(str::to_string)
                .ok_or_else(|| {
                    BuildError::InvalidConfiguration(format!(
                        "path '{}' cannot be written into a CMake toolchain file",
                        path.display()
                    ))
                })
        };
        let mut out = format!(
            "# Generated by Crux for target '{}'. Do not edit.\n",
            config.name
        );
        let mut set = |name: &str, value: &str| {
            out.push_str(&format!("set({name} {})\n", cmake_string(value)));
        };
        set(
            "CMAKE_SYSTEM_NAME",
            match config.system {
                TargetSystem::Linux => "Linux",
                TargetSystem::None => "Generic",
            },
        );
        set("CMAKE_SYSTEM_PROCESSOR", &config.processor);

        // CMake reads a compiler list as the program and its fixed arguments.
        // Assembly sources are compiled by the C compiler, with the C flags.
        for (language, compiler, flags) in [
            ("C", &self.c, &config.c_flags),
            ("CXX", &self.cxx, &config.cxx_flags),
            ("ASM", &self.c, &config.c_flags),
        ] {
            let mut command = vec![utf8(&compiler.path)?];
            command.extend(compiler.args.iter().cloned());
            set(&format!("CMAKE_{language}_COMPILER"), &command.join(";"));
            if compiler.is_clang {
                set(&format!("CMAKE_{language}_COMPILER_TARGET"), &config.triple);
            }
            set(&format!("CMAKE_{language}_FLAGS_INIT"), &flags.join(" "));
        }
        for kind in ["EXE", "SHARED", "MODULE"] {
            set(
                &format!("CMAKE_{kind}_LINKER_FLAGS_INIT"),
                &config.linker_flags.join(" "),
            );
        }
        let (ar, ranlib) = (utf8(&self.ar.path)?, utf8(&self.ranlib.path)?);
        if let Some(sysroot) = &self.sysroot {
            set("CMAKE_SYSROOT", &utf8(sysroot)?);
        }
        // There may be no way to link a program before the project's own start
        // code and linker script are in place.
        if config.system == TargetSystem::None {
            set("CMAKE_TRY_COMPILE_TARGET_TYPE", "STATIC_LIBRARY");
        }
        if self.isolated() {
            set("CMAKE_FIND_ROOT_PATH_MODE_PROGRAM", "NEVER");
            for kind in ["LIBRARY", "INCLUDE", "PACKAGE"] {
                set(&format!("CMAKE_FIND_ROOT_PATH_MODE_{kind}"), "ONLY");
            }
        }
        for (name, value) in [("CMAKE_AR", ar), ("CMAKE_RANLIB", ranlib)] {
            out.push_str(&format!(
                "set({name} {} CACHE FILEPATH \"\" FORCE)\n",
                cmake_string(&value)
            ));
        }
        Ok(out)
    }

    /// `-DCMAKE_FIND_ROOT_PATH` for an isolated build: the dependency prefixes
    /// are the only places besides the sysroot where anything is found. With
    /// none, `empty` stands in, as an empty list would search this machine.
    pub(crate) fn find_root_argument<'a>(
        &self,
        prefixes: impl IntoIterator<Item = &'a Path>,
        empty: &Path,
    ) -> Option<String> {
        if !self.isolated() {
            return None;
        }
        let mut roots: Vec<String> = prefixes
            .into_iter()
            .map(|prefix| prefix.to_string_lossy().into_owned())
            .collect();
        if roots.is_empty() {
            roots.push(empty.to_string_lossy().into_owned());
        }
        Some(format!("-DCMAKE_FIND_ROOT_PATH={}", roots.join(";")))
    }
}
