//! Application builds must follow the compiler environment of the current
//! invocation: `CC`/`CXX` (including wrapper commands) and `CFLAGS`,
//! `CXXFLAGS` and `LDFLAGS`. Nothing may survive from an earlier build.

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

const SOURCE: &str = "#include <stdio.h>\n\
int main(void) {\n\
#ifdef LEAK\n\
    puts(\"LEAKED\");\n\
#else\n\
    puts(\"clean\");\n\
#endif\n\
    return 0;\n\
}\n";

struct Project {
    root: PathBuf,
    language: &'static str,
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl Project {
    fn new(name: &str, language: &'static str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        // The space checks that paths are passed as single arguments.
        let root = std::env::temp_dir().join(format!(
            "crux app env {name}_{}_{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(
            root.join("crux.toml"),
            format!(
                "[project]\nname = \"envapp\"\nversion = \"0.1.0\"\nlanguage = \"{language}\"\n"
            ),
        )
        .unwrap();
        let main = if language == "c" {
            "src/main.c"
        } else {
            "src/main.cpp"
        };
        fs::write(root.join(main), SOURCE).unwrap();
        Self { root, language }
    }

    fn crux(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_crux"));
        command.args(args).current_dir(&self.root);
        for key in ["CC", "CXX", "CFLAGS", "CXXFLAGS", "LDFLAGS"] {
            command.env_remove(key);
        }
        command.envs(env.iter().copied()).output().unwrap()
    }

    /// Runs the application and returns everything printed.
    fn run(&self, env: &[(&str, &str)]) -> String {
        let output = self.crux(&["run"], env);
        let text = text(&output);
        assert!(output.status.success(), "{env:?}\n{text}");
        text
    }

    fn build(&self, env: &[(&str, &str)]) {
        let output = self.crux(&["build"], env);
        assert!(output.status.success(), "{env:?}\n{}", text(&output));
    }

    fn fingerprint(&self) -> String {
        fs::read_to_string(self.root.join(".crux/build/debug/crux-build.fingerprint")).unwrap()
    }

    fn executable_modified(&self) -> SystemTime {
        fs::metadata(self.root.join(".crux/build/debug/envapp"))
            .unwrap()
            .modified()
            .unwrap()
    }

    fn flag_variable(&self) -> &'static str {
        if self.language == "c" {
            "CFLAGS"
        } else {
            "CXXFLAGS"
        }
    }
}

fn text(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[test]
fn a_removed_flag_does_not_stay_in_the_build() {
    for (name, language) in [("remove_c", "c"), ("remove_cxx", "cpp")] {
        let project = Project::new(name, language);
        let flag = [(project.flag_variable(), "-DLEAK")];
        assert!(project.run(&flag).contains("LEAKED"));
        assert!(project.run(&[]).contains("clean"), "{language}");
    }
}

#[test]
fn an_added_or_changed_flag_rebuilds() {
    for (name, language) in [("add_c", "c"), ("add_cxx", "cpp")] {
        let project = Project::new(name, language);
        let variable = project.flag_variable();
        assert!(project.run(&[]).contains("clean"));
        assert!(project.run(&[(variable, "-DLEAK")]).contains("LEAKED"));
        assert!(project.run(&[(variable, "-DOTHER")]).contains("clean"));
    }
}

#[test]
fn ldflags_are_applied_and_removed() {
    let project = Project::new("ldflags", "c");
    project.build(&[]);
    let plain = project.fingerprint();

    // The linker map exists only if the flag reached the link step. CMake
    // splits LDFLAGS on spaces, so the map lives outside the project.
    let map = std::env::temp_dir().join(format!("crux_ldflags_{}.map", std::process::id()));
    let flag = format!("-Wl,-Map={}", map.display());
    project.build(&[("LDFLAGS", &flag)]);
    assert!(map.is_file(), "LDFLAGS did not reach the linker");
    assert_ne!(project.fingerprint(), plain);
    fs::remove_file(&map).unwrap();

    project.build(&[]);
    assert!(!map.exists(), "a removed LDFLAGS value was reused");
    assert_eq!(project.fingerprint(), plain);
}

#[test]
fn an_empty_value_differs_from_an_unset_one() {
    let project = Project::new("empty", "c");
    project.build(&[]);
    let unset = project.fingerprint();
    for variable in ["CFLAGS", "CXXFLAGS", "LDFLAGS"] {
        project.build(&[(variable, "")]);
        assert_ne!(project.fingerprint(), unset, "{variable}");
    }
    project.build(&[]);
    assert_eq!(project.fingerprint(), unset);
}

#[test]
fn unchanged_inputs_do_not_rebuild() {
    let project = Project::new("repeat", "cpp");
    let env = [("CXXFLAGS", "-DLEAK"), ("LDFLAGS", "-Wl,--as-needed")];
    project.build(&env);
    let (fingerprint, modified) = (project.fingerprint(), project.executable_modified());
    project.build(&env);
    assert_eq!(project.fingerprint(), fingerprint);
    assert_eq!(project.executable_modified(), modified);
}

/// A tree configured by an older Crux has an older fingerprint and a CMake
/// cache that still holds that build's flags.
#[test]
fn a_tree_with_an_older_fingerprint_is_discarded() {
    let project = Project::new("old_tree", "c");
    project.build(&[]);
    let marker = project.root.join(".crux/build/debug/left-over");
    fs::write(&marker, "x").unwrap();
    fs::write(
        project
            .root
            .join(".crux/build/debug/crux-build.fingerprint"),
        format!("sha256:{}\n", "0".repeat(64)),
    )
    .unwrap();
    project.build(&[]);
    assert!(!marker.exists());
}

#[cfg(unix)]
#[test]
fn compiler_wrapper_commands_are_used() {
    use std::os::unix::fs::PermissionsExt;

    for (name, language, variable, compiler) in [
        ("wrap_c", "c", "CC", "gcc"),
        ("wrap_cxx", "cpp", "CXX", "g++"),
    ] {
        let project = Project::new(name, language);
        // A stand-in for ccache: records its arguments, then runs them.
        let tools = std::env::temp_dir().join(format!("crux_{name}_{}", std::process::id()));
        fs::create_dir_all(&tools).unwrap();
        let wrapper = tools.join("wrapper");
        let log = tools.join("calls.log");
        fs::write(
            &wrapper,
            format!(
                "#!/bin/sh\necho \"$@\" >> '{}'\nexec \"$@\"\n",
                log.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
        let command = format!("{} {compiler}", wrapper.display());
        let env = [(variable, command.as_str())];

        assert!(project.run(&env).contains("clean"), "{language}");
        let calls = fs::read_to_string(&log).unwrap();
        let compiled = |line: &str| line.starts_with(compiler) && line.contains("main.c");
        assert!(calls.lines().any(compiled), "{calls}");

        // Same command again: nothing is recompiled.
        let (fingerprint, modified) = (project.fingerprint(), project.executable_modified());
        project.build(&env);
        assert_eq!(project.fingerprint(), fingerprint);
        assert_eq!(project.executable_modified(), modified);

        // Without the wrapper the tree is rebuilt and the wrapper is not run.
        fs::remove_file(&log).unwrap();
        project.build(&[]);
        assert_ne!(project.fingerprint(), fingerprint);
        assert!(!log.exists(), "the removed wrapper was still used");

        // `crux check` accepts the same command as `crux build`.
        let output = project.crux(&["check"], &env);
        assert!(output.status.success(), "{}", text(&output));
        let _ = fs::remove_dir_all(tools);
    }
}

#[test]
fn an_unusable_compiler_command_is_reported() {
    let project = Project::new("bad_cc", "c");
    let output = project.crux(&["build"], &[("CC", "crux-no-such-wrapper gcc")]);
    assert!(!output.status.success());
    assert!(
        text(&output).contains("CC=crux-no-such-wrapper gcc"),
        "{}",
        text(&output)
    );
}
