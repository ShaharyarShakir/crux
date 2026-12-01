//! `[build] linker_script`, `[build] post_build` and `[run] command`, end to
//! end through the `crux` binary.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

const HELLO: &str = "#include <stdio.h>\nint main(void) { puts(\"app ran\"); return 0; }\n";

struct Project {
    base: PathBuf,
    root: PathBuf,
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

impl Project {
    /// A C project, in a directory whose name contains spaces, with `extra`
    /// appended to the manifest.
    fn new(name: &str, extra: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let base = std::env::temp_dir().join(format!(
            "crux_commands_{name}_{}_{nanos}",
            std::process::id()
        ));
        let root = base.join("my project");
        fs::create_dir_all(root.join("src")).unwrap();
        let project = Self { base, root };
        project.manifest(extra);
        project.write("src/main.c", HELLO);
        project
    }

    fn manifest(&self, extra: &str) {
        self.write(
            "crux.toml",
            &format!("[project]\nname = \"cmd\"\nversion = \"0.1.0\"\nlanguage = \"c\"\n{extra}"),
        );
    }

    fn write(&self, path: &str, content: &str) {
        let path = self.root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn script(&self, path: &str, body: &str) {
        self.write(path, &format!("#!/bin/sh\n{body}"));
        fs::set_permissions(self.root.join(path), fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn read(&self, path: &str) -> String {
        fs::read_to_string(self.root.join(path)).unwrap_or_else(|e| panic!("{path}: {e}"))
    }

    fn crux(&self, args: &[&str]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_crux"));
        for key in ["CC", "CXX", "CFLAGS", "CXXFLAGS", "LDFLAGS"] {
            command.env_remove(key);
        }
        command
            .args(args)
            .current_dir(&self.root)
            .env("CRUX_HOME", self.base.join("home"))
            .env("XDG_CACHE_HOME", self.base.join("cache"))
            .output()
            .unwrap()
    }

    fn succeed(&self, args: &[&str]) -> String {
        let output = self.crux(args);
        assert!(output.status.success(), "{args:?}\n{}", text(&output));
        text(&output)
    }

    fn fail(&self, args: &[&str]) -> String {
        let output = self.crux(args);
        assert!(!output.status.success(), "{args:?}\n{}", text(&output));
        text(&output)
    }
}

fn text(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

// ---- linker scripts --------------------------------------------------------

const FREESTANDING: &str = "[build]\n\
c_flags = [\"-ffreestanding\", \"-fno-pie\", \"-fno-stack-protector\"]\n\
linker_flags = [\"-nostdlib\", \"-static\", \"-no-pie\", \"-Wl,--build-id=none\"]\n\
linker_script = \"boot/linker.ld\"\n";

fn linker_script(address: u64) -> String {
    format!(
        "ENTRY(kmain)\nSECTIONS {{\n  . = {address:#x};\n  .text : {{ *(.text*) }}\n  \
         .rodata : {{ *(.rodata*) }}\n  .data : {{ *(.data*) }}\n  .bss : {{ *(.bss*) }}\n  \
         /DISCARD/ : {{ *(.eh_frame) *(.note*) }}\n}}\n"
    )
}

/// The entry address of the built ELF64 executable.
fn entry_address(project: &Project) -> u64 {
    let elf = fs::read(project.root.join(".crux/build/debug/cmd")).unwrap();
    assert_eq!(&elf[..4], b"\x7fELF");
    u64::from_le_bytes(elf[24..32].try_into().unwrap())
}

#[cfg(target_os = "linux")]
#[test]
fn a_linker_script_lays_out_the_application_and_edits_relink_it() {
    let project = Project::new("linker", FREESTANDING);
    project.write("src/main.c", "void kmain(void) { for (;;) {} }\n");
    project.write("boot/linker.ld", &linker_script(0x100000));
    let output = project.succeed(&["build"]);
    assert!(output.contains("Linker script: boot/linker.ld"), "{output}");
    assert_eq!(entry_address(&project), 0x100000);
    // Registered explicitly: not every CMake and linker pair tracks the script
    // through a linker dependency file.
    let generated = project.read(".crux/build/generated/CMakeLists.txt");
    assert!(
        generated.contains("PROPERTY LINK_DEPENDS\n")
            && generated.contains("my project/boot/linker.ld\"\n"),
        "{generated}"
    );
    let fingerprint = project.read(".crux/build/debug/crux-build.fingerprint");

    // Only the script changes: the same tree relinks.
    project.write("boot/linker.ld", &linker_script(0x200000));
    project.succeed(&["build"]);
    assert_eq!(entry_address(&project), 0x200000);
    assert_eq!(
        project.read(".crux/build/debug/crux-build.fingerprint"),
        fingerprint
    );

    // Naming another script is a configuration change.
    project.write("other.ld", &linker_script(0x300000));
    project.manifest(&FREESTANDING.replace("boot/linker.ld", "other.ld"));
    project.succeed(&["build"]);
    assert_eq!(entry_address(&project), 0x300000);
    assert_ne!(
        project.read(".crux/build/debug/crux-build.fingerprint"),
        fingerprint
    );
}

#[test]
fn a_missing_or_irregular_linker_script_is_reported() {
    let project = Project::new("no_linker", "[build]\nlinker_script = \"nope.ld\"\n");
    let output = project.fail(&["build"]);
    assert!(output.contains("nope.ld"), "{output}");
    assert!(output.contains("[build] linker_script"), "{output}");

    project.manifest("[build]\nlinker_script = \"src\"\n");
    let output = project.fail(&["build"]);
    assert!(output.contains("not a regular file"), "{output}");

    project.manifest("[build]\nlinker_script = \"\"\n");
    let output = project.fail(&["build"]);
    assert!(output.contains("linker_script"), "{output}");
}

// ---- post-build commands ---------------------------------------------------

#[test]
fn post_build_runs_in_order_with_placeholders_and_argument_boundaries() {
    let project = Project::new(
        "post",
        "[build]\npost_build = [\n  [\"sh\", \"scripts/record.sh\", \"{artifact}\", \"{out_dir}/os.iso\", \
         \"{profile}\", \"two words\", \"$HOME; echo injected\"],\n  \
         [\"scripts/my tool.sh\"]\n]\n",
    );
    project.script(
        "scripts/record.sh",
        "for a in \"$@\"; do printf '<%s>\\n' \"$a\"; done > args.txt\n\
         test -x \"$1\" || exit 3\n\
         printf '%s\\n' \"$CRUX_ARTIFACT\" \"$CRUX_OUT_DIR\" \"$CRUX_PROFILE\" \"$CRUX_PROJECT_DIR\" > env.txt\n",
    );
    project.script(
        "scripts/my tool.sh",
        "test -f args.txt && echo second > second.txt\n",
    );

    let output = project.succeed(&["build", "--release"]);
    assert!(output.contains("Running post-build command:"), "{output}");
    assert!(output.contains("scripts/record.sh"), "{output}");

    let root = project.root.canonicalize().unwrap();
    let out_dir = root.join(".crux/build/release");
    let artifact = out_dir.join("cmd");
    assert_eq!(
        project.read("args.txt"),
        format!(
            "<{}>\n<{}/os.iso>\n<release>\n<two words>\n<$HOME; echo injected>\n",
            artifact.display(),
            out_dir.display()
        )
    );
    assert_eq!(
        project.read("env.txt"),
        format!(
            "{}\n{}\nrelease\n{}\n",
            artifact.display(),
            out_dir.display(),
            root.display()
        )
    );
    assert_eq!(project.read("second.txt"), "second\n");

    // It is also printed with --quiet.
    let output = project.succeed(&["--quiet", "build", "--release"]);
    assert!(output.contains("Running post-build command:"), "{output}");
}

#[test]
fn a_failed_post_build_command_fails_the_build_and_stops() {
    let project = Project::new(
        "post_fail",
        "[build]\npost_build = [[\"sh\", \"-c\", \"exit 9\"], [\"sh\", \"-c\", \"echo x > later\"]]\n",
    );
    let output = project.fail(&["build"]);
    assert!(output.contains("post-build command failed"), "{output}");
    assert!(output.contains("exit status: 9"), "{output}");
    assert!(!output.contains("Build successful"), "{output}");
    assert!(!project.root.join("later").exists());

    // `crux run` does not run the application either.
    let output = project.fail(&["run"]);
    assert!(!output.contains("app ran"), "{output}");

    project.manifest("[build]\npost_build = [[\"crux-no-such-program\"]]\n");
    let output = project.fail(&["build"]);
    assert!(output.contains("could not be started"), "{output}");
    assert!(output.contains("crux-no-such-program"), "{output}");
}

#[test]
fn post_build_does_not_run_after_a_failed_build() {
    let project = Project::new(
        "post_broken",
        "[build]\npost_build = [[\"sh\", \"-c\", \"echo x > ran\"]]\n",
    );
    project.write("src/main.c", "int main(void) { return missing; }\n");
    project.fail(&["build"]);
    assert!(!project.root.join("ran").exists());
}

#[test]
fn dependency_manifests_never_run_commands() {
    let project = Project::new("post_dep", "[dependencies]\nlib = { path = \"../lib\" }\n");
    let marker = project.base.join("dependency-ran");
    let command = format!("[\"sh\", \"-c\", \"echo x > '{}'\"]", marker.display());
    for (path, content) in [
        (
            "../lib/crux.toml",
            format!(
                "[project]\nname = \"lib\"\nversion = \"1.0.0\"\n\n\
                 [build]\npost_build = [{command}]\n\n[run]\ncommand = {command}\n"
            ),
        ),
        (
            "../lib/package.toml",
            "[package]\nname = \"lib\"\nversion = \"1.0.0\"\n".to_string(),
        ),
        (
            "../lib/CMakeLists.txt",
            "cmake_minimum_required(VERSION 3.16)\nproject(lib C)\nadd_library(lib STATIC lib.c)\n\
             install(TARGETS lib ARCHIVE DESTINATION lib)\n"
                .to_string(),
        ),
        ("../lib/lib.c", "int lib(void) { return 1; }\n".to_string()),
    ] {
        project.write(path, &content);
    }
    project.succeed(&["lock"]);
    let output = project.succeed(&["run"]);
    assert!(output.contains("app ran"), "{output}");
    assert!(!marker.exists(), "a dependency's command ran");
}

// ---- custom run commands ---------------------------------------------------

#[test]
fn a_run_command_replaces_the_application_and_receives_arguments() {
    let project = Project::new(
        "run",
        "\n[run]\ncommand = [\n  \"scripts/emulator.sh\",\n  \"-cdrom\",\n  \"{out_dir}/os.iso\",\n  \
         \"{artifact}\"\n]\n",
    );
    project.script(
        "scripts/emulator.sh",
        "for a in \"$@\"; do printf '<%s>\\n' \"$a\"; done > args.txt\n",
    );
    let output = project.succeed(&["run", "--", "two words", "{out_dir}", "-x"]);
    assert!(output.contains("Running run command:"), "{output}");
    assert!(!output.contains("app ran"), "{output}");
    let out_dir = project
        .root
        .canonicalize()
        .unwrap()
        .join(".crux/build/debug");
    assert_eq!(
        project.read("args.txt"),
        format!(
            "<-cdrom>\n<{0}/os.iso>\n<{0}/cmd>\n<two words>\n<{{out_dir}}>\n<-x>\n",
            out_dir.display()
        )
    );
}

#[test]
fn a_run_command_propagates_failures() {
    let project = Project::new(
        "run_fail",
        "\n[run]\ncommand = [\"sh\", \"-c\", \"exit 7\"]\n",
    );
    assert_eq!(project.crux(&["run"]).status.code(), Some(7));

    project.manifest("\n[run]\ncommand = [\"crux-no-such-emulator\"]\n");
    let output = project.fail(&["run"]);
    assert!(output.contains("could not be started"), "{output}");

    // `crux build` does not execute the run command.
    project.manifest("\n[run]\ncommand = [\"sh\", \"-c\", \"echo x > ran\"]\n");
    project.succeed(&["build"]);
    assert!(!project.root.join("ran").exists());

    // Without one, the application runs as before.
    project.manifest("");
    let output = project.succeed(&["run"]);
    assert!(output.contains("app ran"), "{output}");
}

#[test]
fn invalid_command_settings_are_rejected() {
    let project = Project::new("invalid", "");
    for (section, expected) in [
        ("\n[run]\ncommand = []\n", "[run] command"),
        ("\n[run]\ncommand = [\"\"]\n", "[run] command"),
        ("\n[run]\ncommand = \"sh run.sh\"\n", "command"),
        ("\n[run]\nshell = true\n", "shell"),
        ("[build]\npost_build = [[]]\n", "post_build entry 1"),
        ("[build]\npost_build = [\"sh x.sh\"]\n", "post_build"),
    ] {
        project.manifest(section);
        let output = project.fail(&["build"]);
        assert!(output.contains(expected), "{section}\n{output}");
    }

    project.write(
        "crux.toml",
        "[package]\nname = \"cmd\"\nversion = \"0.1.0\"\n\n[run]\ncommand = [\"true\"]\n",
    );
    let output = project.fail(&["check"]);
    assert!(output.contains("[run]"), "{output}");
}

/// `crux add` and `crux remove` edit the manifest line by line; array lines
/// that look like section headers must not confuse them.
#[test]
fn editing_dependencies_keeps_the_command_settings() {
    let commands =
        "[build]\npost_build = [\n  [\"true\"]\n]\n\n[run]\ncommand = [\n  \"true\"\n]\n";
    for (name, manifest_tail) in [
        ("edit_before", format!("\n{commands}")),
        ("edit_after", format!("\n[dependencies]\n\n{commands}")),
        ("edit_first", format!("\n{commands}\n[dependencies]\n")),
    ] {
        let project = Project::new(name, &manifest_tail);
        for (path, content) in [
            (
                "../lib/package.toml",
                "[package]\nname = \"lib\"\nversion = \"1.0.0\"\n",
            ),
            (
                "../lib/CMakeLists.txt",
                "cmake_minimum_required(VERSION 3.16)\nproject(lib C)\n\
                 add_library(lib STATIC lib.c)\ninstall(TARGETS lib ARCHIVE DESTINATION lib)\n",
            ),
            ("../lib/lib.c", "int lib(void) { return 1; }\n"),
        ] {
            project.write(path, content);
        }
        project.succeed(&["add", "lib", "--path", "../lib"]);
        let added = project.read("crux.toml");
        assert!(added.contains("lib = "), "{added}");
        assert!(added.contains(commands.trim_end()), "{added}");
        project.succeed(&["build"]);

        project.succeed(&["remove", "lib"]);
        let removed = project.read("crux.toml");
        assert!(!removed.contains("lib = "), "{removed}");
        assert!(removed.contains(commands.trim_end()), "{removed}");
        project.succeed(&["build"]);
    }
}
