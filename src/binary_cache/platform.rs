//! What a build fingerprint does not say about a machine.
//!
//! The fingerprint was designed for a cache on one machine: with default
//! compilers it names them by their `--version` line only, and says nothing
//! about the operating system, the architecture, the C library or the target.
//! The cache key adds all of that. Fingerprints themselves are unchanged.
//!
//! Only Linux with glibc is supported; anywhere else nothing is shared.

use super::sha256_hex;
use crate::build::metadata::{BuildConfiguration, SelectedCompiler, SelectedToolchain};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::process::{Command, Stdio};

/// Variables that change what a compiler produces and are not fingerprinted.
const BUILD_VARIABLES: [&str; 17] = [
    "ASM",
    "ASMFLAGS",
    "CMAKE_INCLUDE_PATH",
    "CMAKE_LIBRARY_PATH",
    "CMAKE_PROGRAM_PATH",
    "COMPILER_PATH",
    "CPATH",
    "CPLUS_INCLUDE_PATH",
    "CPPFLAGS",
    "C_INCLUDE_PATH",
    "GCC_EXEC_PREFIX",
    "LIBRARY_PATH",
    "NIX_CFLAGS_COMPILE",
    "NIX_CFLAGS_LINK",
    "NIX_HARDENING_ENABLE",
    "NIX_LDFLAGS",
    "SDKROOT",
];

/// The platform half of a cache key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Platform {
    pub os: String,
    pub arch: String,
    pub c_library: String,
    pub cxx_library: String,
    pub c_target: String,
    pub cxx_target: String,
    /// Digest of the compiler's predefined macros under the effective flags:
    /// default `-march`, ABI and hardening choices.
    pub c_macros: String,
    pub cxx_macros: String,
    /// First line of the linker's and the assembler's `--version`.
    pub linker: String,
    pub assembler: String,
    /// Digest of the variables above that are set.
    pub environment: String,
}

/// The standard output of `compiler` run with `args` on `input`.
fn run(compiler: &SelectedCompiler, args: &[&str], input: &str) -> Result<String, String> {
    let fail = |problem: String| format!("'{}' {problem}", compiler.path.display());
    let mut child = Command::new(&compiler.path)
        .args(&compiler.args)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|err| fail(format!("cannot be run: {err}")))?;
    if let Some(mut stdin) = child.stdin.take() {
        // A compiler that exits without reading reports through its status.
        let _ = stdin.write_all(input.as_bytes());
    }
    let output = child
        .wait_with_output()
        .map_err(|err| fail(format!("cannot be run: {err}")))?;
    if !output.status.success() {
        return Err(fail(format!("failed on {}", args.join(" "))));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn macros(
    compiler: &SelectedCompiler,
    language: &str,
    flags: &[&str],
    input: &str,
) -> Result<Vec<String>, String> {
    let mut args = flags.to_vec();
    args.extend(["-dM", "-E", "-x", language, "-"]);
    let mut lines: Vec<String> = run(compiler, &args, input)?
        .lines()
        .map(str::to_string)
        .collect();
    lines.sort();
    Ok(lines)
}

fn value<'a>(macros: &'a [String], name: &str) -> Option<&'a str> {
    macros.iter().find_map(|line| {
        line.strip_prefix("#define ")?
            .strip_prefix(name)?
            .strip_prefix(' ')
    })
}

fn tool_version(compiler: &SelectedCompiler, tool: &str) -> Result<String, String> {
    let program = run(compiler, &[&format!("-print-prog-name={tool}")], "")?;
    let output = Command::new(&program)
        .arg("--version")
        .output()
        .map_err(|err| format!("cannot run '{program}': {err}"))?;
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .next()
        .filter(|_| output.status.success())
        .map(|line| line.trim().to_string())
        .ok_or_else(|| format!("'{program} --version' failed"))
}

/// Nix adds `-rpath <shell directory>/outputs/out/lib` to every link. It only
/// extends the runtime search path, and differs between project directories.
fn without_nix_shell_rpath(flags: &str) -> String {
    let words: Vec<&str> = flags.split_whitespace().collect();
    let mut kept = Vec::new();
    let mut index = 0;
    while index < words.len() {
        if words[index] == "-rpath"
            && words
                .get(index + 1)
                .is_some_and(|path| path.ends_with("/outputs/out/lib"))
        {
            index += 2;
            continue;
        }
        kept.push(words[index]);
        index += 1;
    }
    kept.join(" ")
}

/// The platform a build with `toolchain` and `config` is for, or why that
/// build must not be shared.
pub(crate) fn detect(
    toolchain: &SelectedToolchain,
    config: &BuildConfiguration,
) -> Result<Platform, String> {
    let variable = |key: &str| {
        config
            .extra_env
            .get(key)
            .cloned()
            .or_else(|| std::env::var_os(key).map(|v| v.to_string_lossy().into_owned()))
    };
    let flags = |key: &str| {
        config
            .extra_env
            .get(key)
            .or_else(|| toolchain.ambient_flags.get(key))
            .cloned()
            .unwrap_or_default()
    };
    let (c_flags, cxx_flags) = (flags("CFLAGS"), flags("CXXFLAGS"));

    let mut environment = String::new();
    for key in BUILD_VARIABLES {
        if let Some(value) = variable(key) {
            let value = if key == "NIX_LDFLAGS" {
                without_nix_shell_rpath(&value)
            } else {
                value
            };
            environment.push_str(&format!("{key}={}:{value}\n", value.len()));
        }
    }

    // Code generated for this processor must not run on another one.
    let native = config
        .cmake_args
        .iter()
        .chain(&config.meson_args)
        .map(String::as_str)
        .chain([c_flags.as_str(), cxx_flags.as_str(), environment.as_str()])
        .chain(
            toolchain
                .c_compiler
                .iter()
                .chain(&toolchain.cxx_compiler)
                .flat_map(|compiler| compiler.args.iter().map(String::as_str)),
        )
        .any(|text| text.contains("=native"));
    if native {
        return Err("it is built for this machine's processor ('=native' flags)".to_string());
    }
    if std::env::consts::OS != "linux" {
        return Err("only Linux with glibc is supported".to_string());
    }

    let c = toolchain
        .c_compiler
        .as_ref()
        .ok_or("no C compiler was found")?;
    let c_flags: Vec<&str> = c_flags.split_whitespace().collect();
    let features = macros(c, "c", &c_flags, "#include <features.h>\n")?;
    let c_library = match (
        value(&features, "__GLIBC__"),
        value(&features, "__GLIBC_MINOR__"),
    ) {
        // uClibc also defines the glibc macros.
        (Some(major), Some(minor)) if value(&features, "__UCLIBC__").is_none() => {
            format!("glibc {major}.{minor}")
        }
        _ => return Err("the C library is not glibc".to_string()),
    };
    let c_target = run(c, &[c_flags.as_slice(), &["-dumpmachine"]].concat(), "")?;
    let c_macros = macros(c, "c", &c_flags, "")?;

    let none = || "none".to_string();
    let (mut cxx_library, mut cxx_target, mut cxx_macros) = (none(), none(), none());
    if let Some(cxx) = &toolchain.cxx_compiler {
        let cxx_flags: Vec<&str> = cxx_flags.split_whitespace().collect();
        let library = macros(cxx, "c++", &cxx_flags, "#include <cstddef>\n")?;
        let described: Vec<String> = [
            "__GLIBCXX__",
            "_GLIBCXX_RELEASE",
            "_GLIBCXX_USE_CXX11_ABI",
            "_LIBCPP_VERSION",
            "_LIBCPP_ABI_VERSION",
        ]
        .iter()
        .filter_map(|name| Some(format!("{name}={}", value(&library, name)?)))
        .collect();
        if described.is_empty() {
            return Err("the C++ standard library cannot be identified".to_string());
        }
        cxx_library = described.join(" ");
        cxx_target = run(cxx, &[cxx_flags.as_slice(), &["-dumpmachine"]].concat(), "")?;
        cxx_macros = sha256_hex(macros(cxx, "c++", &cxx_flags, "")?.join("\n").as_bytes());
    }

    Ok(Platform {
        os: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
        c_library,
        cxx_library,
        c_target,
        cxx_target,
        c_macros: sha256_hex(c_macros.join("\n").as_bytes()),
        cxx_macros,
        linker: tool_version(c, "ld")?,
        assembler: tool_version(c, "as")?,
        environment: sha256_hex(environment.as_bytes()),
    })
}

/// The key of a cache entry: the fingerprint of the build plus its platform.
pub fn cache_key(fingerprint: &str, build_system: &str, platform: &Platform) -> String {
    let mut bytes = Vec::new();
    for (label, value) in [
        ("format", "crux-binary-cache-key-v1"),
        ("fingerprint", fingerprint),
        ("build_system", build_system),
        ("os", &platform.os),
        ("arch", &platform.arch),
        ("c_library", &platform.c_library),
        ("cxx_library", &platform.cxx_library),
        ("c_target", &platform.c_target),
        ("cxx_target", &platform.cxx_target),
        ("c_macros", &platform.c_macros),
        ("cxx_macros", &platform.cxx_macros),
        ("linker", &platform.linker),
        ("assembler", &platform.assembler),
        ("environment", &platform.environment),
    ] {
        bytes.extend_from_slice(format!("{label}={}:{value}\n", value.len()).as_bytes());
    }
    format!("sha256:{}", sha256_hex(&bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn platform() -> Platform {
        let text = |value: &str| value.to_string();
        Platform {
            os: text("linux"),
            arch: text("x86_64"),
            c_library: text("glibc 2.40"),
            cxx_library: text("lib"),
            c_target: text("x86_64-linux-gnu"),
            cxx_target: text("x86_64-linux-gnu"),
            c_macros: text("a"),
            cxx_macros: text("b"),
            linker: text("ld 2.43"),
            assembler: text("as 2.43"),
            environment: text("e"),
        }
    }

    #[test]
    fn every_platform_field_changes_the_key() {
        let base = cache_key("sha256:f", "cmake", &platform());
        let mut seen = std::collections::BTreeSet::from([
            base,
            cache_key("sha256:g", "cmake", &platform()),
            cache_key("sha256:f", "meson", &platform()),
        ]);
        assert_eq!(seen.len(), 3);
        let changes: [fn(&mut Platform); 11] = [
            |p| p.os.push('x'),
            |p| p.arch.push('x'),
            |p| p.c_library.push('x'),
            |p| p.cxx_library.push('x'),
            |p| p.c_target.push('x'),
            |p| p.cxx_target.push('x'),
            |p| p.c_macros.push('x'),
            |p| p.cxx_macros.push('x'),
            |p| p.linker.push('x'),
            |p| p.assembler.push('x'),
            |p| p.environment.push('x'),
        ];
        for change in changes {
            let mut other = platform();
            change(&mut other);
            assert!(seen.insert(cache_key("sha256:f", "cmake", &other)));
        }
    }

    #[test]
    fn native_flags_are_never_shared() {
        let config = BuildConfiguration {
            cmake_args: vec!["-DCMAKE_C_FLAGS=-march=native".into()],
            ..Default::default()
        };
        let err = detect(&SelectedToolchain::default(), &config).unwrap_err();
        assert!(err.contains("=native"), "{err}");
    }

    #[test]
    fn only_the_nix_shell_rpath_is_ignored() {
        assert_eq!(
            without_nix_shell_rpath("-rpath /a/outputs/out/lib -rpath /opt/lib -L/x"),
            "-rpath /opt/lib -L/x"
        );
    }
}
