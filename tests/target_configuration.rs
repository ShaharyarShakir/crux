//! `[target.<name>]` and `--target`.
//!
//! Selection and isolation are checked with stand-in cross compilers: scripts
//! that report a made-up triple, log their arguments and call the host GCC.
//! The bare-metal tests build a program without any C library and run it, so
//! they need x86-64 Linux; they do not show that cross compilation works.
//! Everything is offline.

#![cfg(unix)]

mod common;

use common::{configure_registry, init_fixture_registry};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

static COUNTER: AtomicUsize = AtomicUsize::new(1);

const PROJECT: &str = "[project]\nname = \"app\"\nversion = \"0.1.0\"\nlanguage = \"c\"\n\n\
     [dependencies]\nmid = { path = \"../mid\" }\n";

/// `app -> mid -> leaf`; `mid` finds `leaf` through its installed prefix.
/// `leaf_value()` is `LEAF_VALUE` (from compiler flags) plus the CMake option
/// `LEAF_EXTRA`, and `mid_value()` is `leaf_value() + 1`.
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

fn text(output: &Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

impl Workspace {
    fn new(prefix: &str) -> Self {
        let id = COUNTER.fetch_add(1, Ordering::SeqCst);
        let root =
            std::env::temp_dir().join(format!("crux_target_{prefix}_{}_{id}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let root = fs::canonicalize(root).unwrap();
        let ws = Self {
            project: root.join("app"),
            registry: init_fixture_registry(&root.join("registry")),
            root,
        };
        ws.package(
            "leaf",
            "",
            "set(LEAF_EXTRA 0 CACHE STRING \"\")\n\
             add_library(leaf STATIC lib.c)\n\
             target_compile_definitions(leaf PRIVATE LEAF_EXTRA=${LEAF_EXTRA})\n",
            "#ifndef LEAF_VALUE\n#define LEAF_VALUE 0\n#endif\n\
             int leaf_value(void) { return LEAF_VALUE + LEAF_EXTRA; }\n",
        );
        ws.package(
            "mid",
            "leaf = { path = \"../leaf\" }\n",
            "find_path(LEAF_INCLUDE leaf.h REQUIRED)\nfind_library(LEAF_LIBRARY leaf REQUIRED)\n\
             add_library(mid STATIC lib.c)\ntarget_include_directories(mid PRIVATE ${LEAF_INCLUDE})\n\
             target_link_libraries(mid PUBLIC ${LEAF_LIBRARY})\n",
            "#include <leaf.h>\nint mid_value(void) { return leaf_value() + 1; }\n",
        );
        ws.write(
            "app/src/main.c",
            "#include <stdio.h>\n#include <mid.h>\n\
             int main(void) { printf(\"mid=%d\\n\", mid_value()); return 0; }\n",
        );
        ws.manifest("");
        ws
    }

    fn package(&self, name: &str, dependencies: &str, cmake: &str, source: &str) {
        self.write(
            &format!("{name}/package.toml"),
            &format!(
                "[package]\nname = \"{name}\"\nversion = \"1.0.0\"\n\n\
                 [build]\nsystem = \"cmake\"\n\n[dependencies]\n{dependencies}"
            ),
        );
        self.write(
            &format!("{name}/CMakeLists.txt"),
            &format!(
                "cmake_minimum_required(VERSION 3.20)\nproject({name} LANGUAGES C)\n{cmake}\
                 install(TARGETS {name} ARCHIVE DESTINATION lib)\ninstall(FILES {name}.h DESTINATION include)\n"
            ),
        );
        self.write(
            &format!("{name}/{name}.h"),
            &format!("int {name}_value(void);\n"),
        );
        self.write(&format!("{name}/lib.c"), source);
    }

    fn write(&self, relative: &str, content: &str) -> PathBuf {
        let path = self.root.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, content).unwrap();
        path
    }

    fn manifest(&self, rest: &str) {
        self.write("app/crux.toml", &format!("{PROJECT}\n{rest}"));
    }

    /// A stand-in cross GCC that reports `triple` and logs every invocation.
    fn compiler(&self, name: &str, real: &str, triple: &str) -> String {
        let log = self.root.join("compiler.log");
        let path = self.write(
            &format!("bin/{name}"),
            &format!(
                "#!/bin/sh\nprintf '{name} %s\\n' \"$*\" >> '{log}'\n\
                 case \"$1\" in\n  -dumpmachine) echo '{triple}'; exit 0 ;;\n\
                 --version) echo '{name} (GCC) 1.0.0'; exit 0 ;;\nesac\nexec {real} \"$@\"\n",
                log = log.display()
            ),
        );
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path.to_str().unwrap().to_string()
    }

    /// `[target.board]` using the stand-in compilers, with `extra` keys.
    fn board(&self, extra: &str) -> String {
        let cc = self.compiler("fake-gcc", "gcc", "fake-none-eabi");
        let cxx = self.compiler("fake-g++", "g++", "fake-none-eabi");
        format!(
            "[target.board]\ntriple = \"fake-none-eabi\"\nsystem = \"linux\"\n\
             processor = \"{}\"\nc = [\"{cc}\"]\ncxx = [\"{cxx}\"]\n{extra}",
            std::env::consts::ARCH
        )
    }

    /// The logged compilations of `source`.
    fn compilations(&self, source: &str) -> Vec<String> {
        fs::read_to_string(self.root.join("compiler.log"))
            .unwrap_or_default()
            .lines()
            .filter(|line| line.contains(" -c ") && line.ends_with(source))
            .map(str::to_string)
            .collect()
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
            "CPATH",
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
        assert!(output.status.success(), "{args:?}\n{}", text(&output));
        text(&output)
    }

    fn crux_fails(&self, args: &[&str]) -> String {
        let output = self.try_crux(args, &[]);
        assert!(!output.status.success(), "{args:?}\n{}", text(&output));
        text(&output)
    }

    fn state(&self, relative: &str) -> PathBuf {
        self.project.join(".crux").join(relative)
    }
}

fn value(output: &str) -> &str {
    output
        .lines()
        .find_map(|line| line.strip_prefix("mid="))
        .unwrap_or_else(|| panic!("no value in\n{output}"))
}

/// The fingerprint recorded as current for a package.
fn current(state: &Path, package: &str) -> String {
    fs::read_to_string(
        state
            .join("installed")
            .join(package)
            .join("1.0.0/current-debug.toml"),
    )
    .unwrap()
}

#[test]
fn a_target_builds_everything_with_its_own_toolchain_and_state() {
    let ws = Workspace::new("isolation");
    let board = ws.board(
        "c_flags = [\"-DLEAF_VALUE=40\"]\n\n[target.board.build]\nc_flags = [\"-DAPP_ONLY\"]\n",
    );
    ws.manifest(&format!("[build]\nc_flags = [\"-DHOST_ONLY\"]\n\n{board}"));

    assert_eq!(value(&ws.crux(&["run"], &[])), "1");
    let host = current(&ws.state(""), "leaf");
    assert!(
        ws.compilations("lib.c").is_empty(),
        "host used the target compiler"
    );

    // Hostile host settings must not reach the target build.
    let environment = [
        ("CC", "/nonexistent/cc"),
        ("CFLAGS", "-DLEAF_VALUE=99"),
        ("CPATH", "/nonexistent/include"),
        ("CMAKE_TOOLCHAIN_FILE", "/nonexistent/toolchain.cmake"),
    ];
    let output = ws.crux(&["run", "--target", "board"], &environment);
    assert_eq!(value(&output), "41", "{output}");
    assert!(
        output.contains("not used for target 'board': CC, CFLAGS"),
        "{output}"
    );

    let libraries = ws.compilations("lib.c");
    assert_eq!(libraries.len(), 2, "{libraries:?}");
    for line in &libraries {
        assert!(line.contains("-DLEAF_VALUE=40"), "{line}");
        for foreign in ["-DAPP_ONLY", "-DHOST_ONLY", "-DLEAF_VALUE=99"] {
            assert!(!line.contains(foreign), "{line}");
        }
    }
    let application = ws.compilations("main.c");
    assert_eq!(application.len(), 1, "{application:?}");
    assert!(application[0].contains("-DAPP_ONLY"), "{application:?}");
    assert!(!application[0].contains("-DHOST_ONLY"), "{application:?}");

    // Separate state; the host installation and build are untouched.
    let target_state = ws.state("targets/board");
    assert!(target_state.join("build/debug/app").is_file());
    assert_ne!(current(&target_state, "leaf"), host);
    assert_eq!(current(&ws.state(""), "leaf"), host);
    let again = ws.crux(&["run"], &[]);
    assert_eq!(value(&again), "1");
    assert!(again.contains("2 installed [debug]"), "{again}");

    let again = ws.crux(&["run", "--target=board"], &[]);
    assert_eq!(value(&again), "41");
    assert!(again.contains("2 installed [debug]"), "{again}");
}

#[test]
fn changed_target_settings_rebuild_dependencies() {
    let ws = Workspace::new("changes");
    let run = |extra: &str| {
        ws.manifest(&ws.board(extra));
        ws.crux(&["run", "--target", "board"], &[])
    };
    assert_eq!(value(&run("c_flags = [\"-DLEAF_VALUE=10\"]\n")), "11");
    assert_eq!(value(&run("c_flags = [\"-DLEAF_VALUE=20\"]\n")), "21");

    let overridden = "c_flags = [\"-DLEAF_VALUE=20\"]\n\n[target.board.packages.leaf]\n\
                      cmake_args = [\"-DLEAF_EXTRA=5\"]\n";
    assert_eq!(value(&run(overridden)), "26");
    assert_eq!(value(&run(&overridden.replace("=5", "=7"))), "28");
    let unchanged = run(&overridden.replace("=5", "=7"));
    assert!(unchanged.contains("2 installed [debug]"), "{unchanged}");

    // A new compiler at the same path.
    let manifest = ws.board("");
    ws.manifest(&manifest);
    ws.crux(&["run", "--target", "board"], &[]);
    let script = ws.root.join("bin/fake-gcc");
    let updated = fs::read_to_string(&script)
        .unwrap()
        .replace("1.0.0", "2.0.0");
    fs::write(&script, updated).unwrap();
    let output = ws.crux(&["run", "--target", "board"], &[]);
    assert!(
        output.contains("compiler or build environment changed"),
        "{output}"
    );
}

#[test]
fn compiler_wrappers_package_builds_and_integration_use_the_target() {
    let ws = Workspace::new("commands");
    let cc = ws.compiler("fake-gcc", "gcc", "fake-none-eabi");
    // A wrapper command, as `ccache <compiler>` would be.
    let manifest = ws.board("c_flags = [\"-DLEAF_VALUE=3\"]\n").replace(
        &format!("c = [\"{cc}\"]"),
        &format!("c = [\"env\", \"{cc}\"]"),
    );
    ws.manifest(&manifest);

    assert_eq!(value(&ws.crux(&["run", "--target", "board"], &[])), "4");
    ws.crux(&["install", "--target", "board"], &[]);
    ws.crux(
        &["build", "leaf", "--target", "board", "--profile", "debug"],
        &[],
    );
    assert!(ws.state("targets/board/builds/leaf").is_dir());
    assert!(!ws.state("builds").exists(), "wrote host build state");
    assert!(!ws.state("installed").exists(), "wrote host installations");

    let output = ws.crux(
        &[
            "integrate",
            "cmake",
            "--target",
            "board",
            "--profile",
            "debug",
        ],
        &[],
    );
    assert!(output.contains("targets/board/cmake"), "{output}");
    // The generated file checks that every installation it names exists.
    let script = ws.state("targets/board/cmake/CruxDependencies.cmake");
    let checked = Command::new("cmake")
        .arg("-P")
        .arg(&script)
        .output()
        .unwrap();
    assert!(checked.status.success(), "{}", text(&checked));
}

#[test]
fn target_mistakes_are_reported() {
    let ws = Workspace::new("errors");
    ws.manifest(&ws.board(""));

    let output = ws.crux_fails(&["build", "--target", "other"]);
    assert!(
        output.contains("unknown target 'other'; declared targets: board"),
        "{output}"
    );
    let output = ws.crux_fails(&["run", "--target", "board", "--bin", "src/main.c"]);
    assert!(output.contains("--target needs a project"), "{output}");

    // A host compiler placed in a target.
    ws.manifest(
        &ws.board("")
            .replace("triple = \"fake-none-eabi\"", "triple = \"other-triple\""),
    );
    let output = ws.crux_fails(&["build", "--target", "board"]);
    assert!(output.contains("not for triple 'other-triple'"), "{output}");

    ws.manifest(&ws.board("[target.board.packages.absent]\ncmake_args = [\"-DX=1\"]\n"));
    let output = ws.crux_fails(&["build", "--target", "board"]);
    assert!(output.contains("not a dependency"), "{output}");

    // A definition that would override the toolchain.
    ws.manifest(&ws.board(""));
    let definition = ws.root.join("leaf/package.toml");
    let original = fs::read_to_string(&definition).unwrap();
    fs::write(
        &definition,
        original.replace(
            "system = \"cmake\"",
            "system = \"cmake\"\ncmake_args = [\"-DCMAKE_C_FLAGS=-O0\"]",
        ),
    )
    .unwrap();
    let output = ws.crux_fails(&["build", "--target", "board"]);
    assert!(output.contains("CMAKE_C_FLAGS"), "{output}");

    // The other ways CMake accepts to replace it.
    for (arguments, expected) in [
        (r#"["--toolchain=other.cmake"]"#, "--toolchain"),
        (r#"["-Cpreset.cmake"]"#, "-Cpreset.cmake"),
    ] {
        fs::write(
            &definition,
            original.replace(
                "system = \"cmake\"",
                &format!("system = \"cmake\"\ncmake_args = {arguments}"),
            ),
        )
        .unwrap();
        let output = ws.crux_fails(&["build", "--target", "board"]);
        assert!(output.contains("override the toolchain"), "{output}");
        assert!(output.contains(expected), "{output}");
    }

    fs::write(&definition, original.replace("\"cmake\"", "\"meson\"")).unwrap();
    ws.write("leaf/meson.build", "project('leaf', 'c')\n");
    let output = ws.crux_fails(&["build", "--target", "board"]);
    assert!(
        output.contains("Meson packages cannot be built"),
        "{output}"
    );
}

/// A bare-metal style program: no C library, its own entry point and linker
/// script, and an exit through the kernel so the host can run it.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[test]
fn a_freestanding_target_builds_links_and_runs() {
    freestanding("gcc", "g++");
}

/// The same with Clang, which is told the triple instead of having one built
/// in. Skipped where Clang is not installed.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[test]
fn a_freestanding_clang_target_builds_links_and_runs() {
    if Command::new("clang++").arg("--version").output().is_ok() {
        freestanding("clang", "clang++");
    }
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn freestanding(cc: &str, cxx: &str) {
    let ws = Workspace::new(cc);
    let triple = Command::new(cc).arg("-dumpmachine").output().unwrap();
    let triple = String::from_utf8_lossy(&triple.stdout).trim().to_string();
    // A header of this machine, at a path a package hardcodes (as it might
    // `/usr/include`). A bare-metal build must not find it.
    ws.write("machine/include/hostonly.h", "");
    let leaf = ws.root.join("leaf/CMakeLists.txt");
    let probe = format!(
        "{}find_path(HOSTONLY hostonly.h PATHS \"{}\")\nfile(WRITE \"{}\" \"${{HOSTONLY}}\")\n",
        fs::read_to_string(&leaf).unwrap(),
        ws.root.join("machine/include").display(),
        ws.root.join("found.txt").display()
    );
    fs::write(&leaf, probe).unwrap();
    let found = || fs::read_to_string(ws.root.join("found.txt")).unwrap();
    ws.write(
        "app/src/main.c",
        "#include <mid.h>\nvoid _start(void) {\n\
         \x20 __asm__ volatile(\"syscall\" : : \"a\"(60L), \"D\"((long)mid_value()) : \"rcx\", \"r11\", \"memory\");\n\
         \x20 __builtin_unreachable();\n}\n",
    );
    ws.write(
        "app/linker/bare.ld",
        "ENTRY(_start)\nSECTIONS {\n  . = 0x400000 + SIZEOF_HEADERS;\n  .text : { *(.text*) }\n\
         \x20 .rodata : { *(.rodata*) }\n  . = ALIGN(0x1000);\n  .data : { *(.data*) }\n\
         \x20 .bss : { *(.bss*) *(COMMON) }\n  /DISCARD/ : { *(.eh_frame) *(.note*) }\n}\n",
    );
    let flags = "[\"-ffreestanding\", \"-fno-stack-protector\", \"-fno-pie\", \
                 \"-fno-asynchronous-unwind-tables\", \"-DLEAF_VALUE=6\"]";
    let target = format!(
        "[target.bare]\ntriple = \"{triple}\"\nsystem = \"none\"\nprocessor = \"x86_64\"\n\
         c = [\"{cc}\"]\ncxx = [\"{cxx}\"]\nc_flags = {flags}\ncxx_flags = {flags}\n\
         linker_flags = [\"-nostdlib\", \"-static\", \"-no-pie\"]\n\n\
         [target.bare.build]\nlinker_script = \"linker/bare.ld\"\n\
         post_build = [[\"cp\", \"{{artifact}}\", \"{{out_dir}}/{{target}}.image\"]]\n"
    );
    // The host settings would break a program without a C library.
    let host = "[build]\nlinker_flags = [\"-lthis-library-does-not-exist\"]\n\
                post_build = [[\"false\"]]\n\n[run]\ncommand = [\"false\"]\n\n";
    ws.manifest(&format!("{host}{target}"));

    // Control: a host build does find the header.
    ws.crux(&["lock"], &[]);
    ws.crux(&["install", "--profile", "debug"], &[]);
    assert!(found().ends_with("machine/include"), "{}", found());

    // Built, but not runnable here without a declared command.
    let output = ws.try_crux(&["run", "--target", "bare"], &[]);
    assert!(!output.status.success(), "{}", text(&output));
    assert_eq!(found(), "HOSTONLY-NOTFOUND");
    let output = text(&output);
    assert!(output.contains("set [target.bare.run] command"), "{output}");
    assert!(ws.state("targets/bare/build/debug/bare.image").is_file());

    ws.manifest(&format!(
        "{host}{target}\n[target.bare.run]\ncommand = [\"{{artifact}}\"]\n"
    ));
    let output = ws.try_crux(&["run", "--target", "bare"], &[]);
    assert_eq!(output.status.code(), Some(7), "{}", text(&output));
}
