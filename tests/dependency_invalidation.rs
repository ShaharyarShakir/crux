//! Installed dependencies must be rebuilt when the compiler, the ambient flags
//! or a CMake toolchain file change.
//!
//! The real `crux` binary builds a temporary local path package with CMake and
//! the host C compiler against an isolated registry. Nothing is fetched.

#![cfg(unix)]

mod common;

use common::{configure_registry, init_fixture_registry};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

static COUNTER: AtomicUsize = AtomicUsize::new(1);

/// `app -> leaf`, where `leaf_value()` returns the macro `LEAF_VALUE`.
struct Workspace {
    root: PathBuf,
    project: PathBuf,
    registry: PathBuf,
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl Workspace {
    fn new(prefix: &str) -> Self {
        let id = COUNTER.fetch_add(1, Ordering::SeqCst);
        let root = std::env::temp_dir().join(format!(
            "crux_invalidation_{prefix}_{}_{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let root = fs::canonicalize(root).unwrap();
        let ws = Self {
            project: root.join("app"),
            registry: init_fixture_registry(&root.join("registry")),
            root,
        };
        ws.write(
            "leaf/package.toml",
            "[package]\nname = \"leaf\"\nversion = \"1.0.0\"\n\n[build]\nsystem = \"cmake\"\n",
        );
        ws.write(
            "leaf/CMakeLists.txt",
            "cmake_minimum_required(VERSION 3.16)\nproject(leaf LANGUAGES C)\n\
             add_library(leaf STATIC lib.c)\ninstall(TARGETS leaf ARCHIVE DESTINATION lib)\n\
             install(FILES leaf.h DESTINATION include)\n",
        );
        ws.write("leaf/leaf.h", "int leaf_value(void);\n");
        ws.write(
            "leaf/lib.c",
            "#ifndef LEAF_VALUE\n#define LEAF_VALUE 0\n#endif\nint leaf_value(void) { return LEAF_VALUE; }\n",
        );
        ws.write(
            "app/crux.toml",
            "[project]\nname = \"app\"\nversion = \"0.1.0\"\nlanguage = \"c\"\n\n\
             [dependencies]\nleaf = { path = \"../leaf\" }\n",
        );
        ws.write(
            "app/src/main.c",
            "#include <stdio.h>\n#include <leaf.h>\n\
             int main(void) { printf(\"leaf=%d\\n\", leaf_value()); return 0; }\n",
        );
        ws
    }

    fn write(&self, relative: &str, content: &str) -> PathBuf {
        let path = self.root.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, content).unwrap();
        path
    }

    /// A `cc` that always defines `LEAF_VALUE`, standing for another compiler.
    fn compiler(&self, name: &str, value: u32) -> String {
        let path = self.write(
            &format!("bin/{name}"),
            &format!(
                "#!/bin/sh\ncase \"$1\" in --version) echo '{name} (GCC) 1.0.0';; \
                 *) exec gcc -DLEAF_VALUE={value} \"$@\";; esac\n"
            ),
        );
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path.to_str().unwrap().to_string()
    }

    fn try_crux(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_crux"));
        configure_registry(
            &mut command,
            &self.registry,
            &self.project.join(".crux/config.toml"),
        );
        for key in [
            "CC",
            "CXX",
            "CFLAGS",
            "CXXFLAGS",
            "LDFLAGS",
            "CMAKE_TOOLCHAIN_FILE",
            "CMAKE_PREFIX_PATH",
            "PKG_CONFIG_PATH",
        ] {
            command.env_remove(key);
        }
        command
            .env("CRUX_HOME", self.root.join("home"))
            .env("CRUX_CACHE_DIR", self.root.join("cache"))
            .envs(env.iter().copied())
            .args(args)
            .current_dir(&self.project)
            .output()
            .unwrap()
    }

    fn crux(&self, args: &[&str], env: &[(&str, &str)]) -> String {
        let output = self.try_crux(args, env);
        let text = format!(
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(output.status.success(), "{args:?} {env:?}\n{text}");
        text
    }

    /// Runs the application and returns the value its dependency was built with.
    fn value(&self, env: &[(&str, &str)]) -> (u32, String) {
        let text = self.crux(&["run"], env);
        let value = text
            .lines()
            .find_map(|line| line.strip_prefix("leaf="))
            .unwrap_or_else(|| panic!("no value in\n{text}"))
            .parse()
            .unwrap();
        (value, text)
    }

    fn record_path(&self) -> PathBuf {
        self.project
            .join(".crux/installed/leaf/1.0.0/current-debug.toml")
    }
}

fn assert_unchanged(text: &str) {
    assert!(text.contains("1 installed [debug]"), "{text}");
}

#[test]
fn changed_flags_rebuild_dependencies() {
    let ws = Workspace::new("cflags");
    assert_eq!(ws.value(&[("CFLAGS", "-DLEAF_VALUE=1")]).0, 1);
    assert_eq!(ws.value(&[("CFLAGS", "-DLEAF_VALUE=2")]).0, 2);

    let (value, text) = ws.value(&[("CFLAGS", "-DLEAF_VALUE=2")]);
    assert_eq!(value, 2);
    assert_unchanged(&text);

    assert_eq!(ws.value(&[]).0, 0, "removing the flags rebuilds too");
}

#[test]
fn a_changed_compiler_rebuilds_dependencies() {
    let ws = Workspace::new("cc");
    let first = ws.compiler("first-cc", 1);
    let second = ws.compiler("second-cc", 2);
    assert_eq!(ws.value(&[("CC", &first)]).0, 1);
    assert_eq!(ws.value(&[("CC", &second)]).0, 2);
    assert_eq!(ws.value(&[("CC", &first)]).0, 1, "switching back");

    let (value, text) = ws.value(&[("CC", &first)]);
    assert_eq!(value, 1);
    assert_unchanged(&text);
}

/// Records written by Crux 0.2.3 and older say nothing about the environment,
/// so one this project built is checked once. An unchanged installation is not
/// rebuilt.
#[test]
fn a_record_without_an_environment_digest_is_checked_once() {
    let ws = Workspace::new("legacy");
    ws.value(&[]);
    let record = fs::read_to_string(ws.record_path()).unwrap();
    let legacy: String = record
        .lines()
        .filter(|line| !line.starts_with("environment_digest"))
        .map(|line| format!("{line}\n"))
        .collect();
    assert_ne!(record, legacy, "{record}");
    fs::write(ws.record_path(), legacy).unwrap();

    let (_, text) = ws.value(&[]);
    assert!(text.contains("[cached]"), "{text}");
    assert_eq!(fs::read_to_string(ws.record_path()).unwrap(), record);

    assert_unchanged(&ws.value(&[]).1);
}

#[test]
fn changed_toolchain_file_contents_rebuild_dependencies() {
    let ws = Workspace::new("toolchain");
    let file = ws.write(
        "toolchain/main.cmake",
        "set(CMAKE_C_FLAGS_INIT \"-DLEAF_VALUE=1\")\n",
    );
    let env = [("CMAKE_TOOLCHAIN_FILE", file.to_str().unwrap())];
    assert_eq!(ws.value(&env).0, 1);

    ws.write(
        "toolchain/main.cmake",
        "set(CMAKE_C_FLAGS_INIT \"-DLEAF_VALUE=2\")\n",
    );
    assert_eq!(ws.value(&env).0, 2);
    assert_unchanged(&ws.value(&env).1);
}

#[test]
fn changes_in_an_included_toolchain_file_rebuild_dependencies() {
    let ws = Workspace::new("include");
    ws.write(
        "toolchain/flags.cmake",
        "set(CMAKE_C_FLAGS_INIT \"-DLEAF_VALUE=1\")\n",
    );
    let file = ws.write(
        "toolchain/main.cmake",
        "include(\"${CMAKE_CURRENT_LIST_DIR}/flags.cmake\")\n",
    );
    let env = [("CMAKE_TOOLCHAIN_FILE", file.to_str().unwrap())];
    assert_eq!(ws.value(&env).0, 1);

    ws.write(
        "toolchain/flags.cmake",
        "set(CMAKE_C_FLAGS_INIT \"-DLEAF_VALUE=2\")\n",
    );
    assert_eq!(ws.value(&env).0, 2);
}

#[test]
fn install_does_not_reuse_a_build_of_another_toolchain_file() {
    let ws = Workspace::new("install");
    let one = ws.write("one.cmake", "set(CMAKE_C_FLAGS_INIT \"-DLEAF_VALUE=1\")\n");
    let two = ws.write("two.cmake", "set(CMAKE_C_FLAGS_INIT \"-DLEAF_VALUE=2\")\n");
    ws.crux(&["lock"], &[]);
    let install = |file: &Path| {
        ws.crux(
            &["install"],
            &[("CMAKE_TOOLCHAIN_FILE", file.to_str().unwrap())],
        )
    };
    assert!(install(&one).contains("[installed] leaf"));
    assert!(install(&two).contains("[installed] leaf"));
    assert!(install(&one).contains("[cached]"));
}

/// CMake lets a command's arguments start on a later line.
#[test]
fn changes_in_an_include_split_across_lines_rebuild_dependencies() {
    let ws = Workspace::new("multiline");
    ws.write(
        "toolchain/flags.cmake",
        "set(CMAKE_C_FLAGS_INIT \"-DLEAF_VALUE=1\")\n",
    );
    let file = ws.write(
        "toolchain/main.cmake",
        "include(\n  \"${CMAKE_CURRENT_LIST_DIR}/flags.cmake\"\n)\n",
    );
    let env = [("CMAKE_TOOLCHAIN_FILE", file.to_str().unwrap())];
    assert_eq!(ws.value(&env).0, 1);

    ws.write(
        "toolchain/flags.cmake",
        "set(CMAKE_C_FLAGS_INIT \"-DLEAF_VALUE=2\")\n",
    );
    assert_eq!(ws.value(&env).0, 2);
}

/// CMake resolves a relative include against the source directory, not the
/// directory of the including file.
#[test]
fn a_relative_include_is_followed_from_the_source_directory() {
    let ws = Workspace::new("relative");
    let file = ws.write(
        "toolchain/main.cmake",
        "include(\"../shared-flags.cmake\" OPTIONAL)\n",
    );
    let env = [("CMAKE_TOOLCHAIN_FILE", file.to_str().unwrap())];
    assert_eq!(ws.value(&env).0, 0);

    // The dependency is configured from a copy of its sources in the cache.
    let builds = ws.project.join(".crux/builds/leaf/1.0.0");
    let build = fs::read_dir(builds)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let metadata = fs::read_to_string(build.join("metadata.toml")).unwrap();
    let source_dir = metadata
        .lines()
        .find_map(|line| line.strip_prefix("source_dir = "))
        .map(|value| PathBuf::from(value.trim_matches(['"', '\''])))
        .unwrap();
    assert!(source_dir.starts_with(&ws.root), "{metadata}");
    let flags = source_dir.parent().unwrap().join("shared-flags.cmake");

    for value in [1, 2] {
        fs::write(
            &flags,
            format!("set(CMAKE_C_FLAGS_INIT \"-DLEAF_VALUE={value}\")\n"),
        )
        .unwrap();
        assert_eq!(ws.value(&env).0, value);
    }
}

/// A package may name a toolchain file inside its own source, which in turn
/// reads one outside it.
#[test]
fn changes_behind_a_relative_toolchain_file_rebuild_dependencies() {
    let ws = Workspace::new("declared");
    let external = ws.write(
        "sdk/flags.cmake",
        "set(CMAKE_C_FLAGS_INIT \"-DLEAF_VALUE=1\")\n",
    );
    ws.write(
        "leaf/package.toml",
        "[package]\nname = \"leaf\"\nversion = \"1.0.0\"\n\n[build]\nsystem = \"cmake\"\n\
         cmake_args = [\"-DCMAKE_TOOLCHAIN_FILE=toolchain.cmake\"]\n",
    );
    ws.write(
        "leaf/toolchain.cmake",
        &format!("include(\"{}\")\n", external.display()),
    );
    assert_eq!(ws.value(&[]).0, 1);
    assert_unchanged(&ws.value(&[]).1);

    ws.write(
        "sdk/flags.cmake",
        "set(CMAKE_C_FLAGS_INIT \"-DLEAF_VALUE=2\")\n",
    );
    assert_eq!(ws.value(&[]).0, 2);
}

#[test]
fn a_self_referencing_environment_value_does_not_hang() {
    let ws = Workspace::new("selfref");
    let file = ws.write(
        "main.cmake",
        "include(\"$ENV{SDK}/flags.cmake\" OPTIONAL)\n",
    );
    ws.crux(&["lock"], &[]);

    let mut child = Command::new(env!("CARGO_BIN_EXE_crux"));
    configure_registry(
        &mut child,
        &ws.registry,
        &ws.project.join(".crux/config.toml"),
    );
    let mut child = child
        .env("CRUX_HOME", ws.root.join("home"))
        .env("CRUX_CACHE_DIR", ws.root.join("cache"))
        .env("CMAKE_TOOLCHAIN_FILE", &file)
        .env("SDK", "$ENV{SDK}")
        .arg("install")
        .current_dir(&ws.project)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > deadline {
            child.kill().unwrap();
            panic!("crux install did not finish");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}
