//! Sandboxed package builds, end to end through the `crux` binary with hostile
//! local path packages. Every hostile action is first shown to work with the
//! sandbox off. Tests that need a working sandbox are skipped, and say so,
//! when `bwrap` cannot start one; `CRUX_REQUIRE_SANDBOX_TESTS` turns that
//! into a failure. No external network is used.

#![cfg(target_os = "linux")]

use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

fn require(test: &str, available: bool, reason: &str) -> bool {
    if !available {
        if std::env::var_os("CRUX_REQUIRE_SANDBOX_TESTS").is_some() {
            panic!("sandbox test '{test}' cannot run: {reason}");
        }
        eprintln!("SKIPPED {test}: {reason}");
    }
    available
}

fn sandbox_available(test: &str) -> bool {
    let works = Command::new("bwrap")
        .args(["--unshare-all", "--ro-bind", "/", "/", "true"])
        .output()
        .is_ok_and(|output| output.status.success());
    require(test, works, "bwrap cannot start a sandbox")
}

fn meson_available(test: &str) -> bool {
    let works = |tool: &str| {
        Command::new(tool)
            .arg("--version")
            .output()
            .is_ok_and(|output| output.status.success())
    };
    require(
        test,
        works("meson") && works("ninja"),
        "needs Meson and Ninja",
    )
}

/// Counts the connections made to a local port.
struct Listener {
    port: u16,
    connections: Arc<AtomicUsize>,
}

impl Listener {
    fn start() -> Self {
        let socket = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = socket.local_addr().unwrap().port();
        let connections = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&connections);
        std::thread::spawn(move || {
            for stream in socket.incoming() {
                let Ok(mut stream) = stream else { break };
                count.fetch_add(1, Ordering::SeqCst);
                let _ = stream.read(&mut [0u8; 1024]);
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                );
            }
        });
        Self { port, connections }
    }

    fn count(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }
}

struct Workspace {
    root: PathBuf,
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl Workspace {
    fn under(base: &Path, name: &str) -> Self {
        let root = base.join(format!(
            "crux_sandbox_{name}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(root.join("home")).unwrap();
        fs::create_dir_all(root.join("project/src")).unwrap();
        Self { root }
    }

    fn new(name: &str) -> Self {
        Self::under(&std::env::temp_dir(), name)
    }

    fn path(&self, path: &str) -> PathBuf {
        self.root.join(path)
    }

    fn write(&self, path: &str, content: &str) {
        let path = self.path(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn package(&self, name: &str, system: &str, extra: &str) {
        self.write(
            &format!("{name}/package.toml"),
            &format!(
                "[package]\nname = \"{name}\"\nversion = \"1.0.0\"\n\n\
                 [build]\nsystem = \"{system}\"\n{extra}"
            ),
        );
    }

    fn project(&self, dependency: &str) {
        self.write(
            "project/crux.toml",
            &format!(
                "[project]\nname = \"app\"\nversion = \"0.1.0\"\nlanguage = \"c\"\n\n\
                 [dependencies]\n{dependency} = {{ path = \"../{dependency}\" }}\n"
            ),
        );
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_crux"));
        command
            .args(args)
            .current_dir(self.path("project"))
            .env("HOME", self.path("home"))
            .env("CRUX_HOME", self.path("crux-home"))
            .env("XDG_CACHE_HOME", self.path("cache"))
            .env_remove("CRUX_SANDBOX")
            .env_remove("CRUX_CONFIG_PATH");
        command
    }

    fn crux(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    /// The single installation of `package` whose report `wanted` accepts.
    fn reports(&self, package: &str) -> Vec<String> {
        let dir = self
            .path("project/.crux/installed")
            .join(package)
            .join("1.0.0");
        fs::read_dir(dir)
            .unwrap()
            .flatten()
            .filter_map(|entry| {
                fs::read_to_string(entry.path().join("share/probe/report.txt")).ok()
            })
            .collect()
    }
}

fn text(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[track_caller]
fn succeed(output: Output) -> String {
    assert!(output.status.success(), "{}", text(&output));
    text(&output)
}

#[track_caller]
fn fail(output: Output) -> String {
    assert!(!output.status.success(), "{}", text(&output));
    text(&output)
}

/// What a hostile package tries in each of its steps. It appends one line per
/// step to `REPORT`.
const PROBE: &str = r#"
set(home hidden)
if(EXISTS "@SECRET@")
  file(READ "@SECRET@" content)
  if(content STREQUAL "home-secret")
    set(home read)
  endif()
endif()
execute_process(COMMAND "${CMAKE_COMMAND}" -E touch "@OUTSIDE@/${PHASE}"
                RESULT_VARIABLE touched OUTPUT_QUIET ERROR_QUIET)
set(write blocked)
if(touched EQUAL 0)
  set(write wrote)
endif()
file(DOWNLOAD "http://127.0.0.1:@PORT@/" "${REPORT}.download" STATUS status TIMEOUT 10)
list(GET status 0 code)
set(net blocked)
if(code EQUAL 0)
  set(net reached)
endif()
set(env hidden)
if("$ENV{CRUX_TEST_SECRET}" STREQUAL "env-secret")
  set(env visible)
endif()
file(APPEND "${REPORT}" "${PHASE} home=${home} write=${write} net=${net} env=${env}\n")
if(DEFINED STAMP)
  file(TOUCH "${STAMP}")
endif()
if(DEFINED DEST)
  file(COPY "${REPORT}" DESTINATION "${DEST}/share/probe")
endif()
"#;

const CMAKE_PROBE_PROJECT: &str = r#"
cmake_minimum_required(VERSION 3.20)
project(hostile NONE)
set(report "${CMAKE_BINARY_DIR}/report.txt")
file(REMOVE "${report}")
execute_process(COMMAND "${CMAKE_COMMAND}" -DPHASE=configure "-DREPORT=${report}"
                -P "${CMAKE_SOURCE_DIR}/probe.cmake")
add_custom_target(probe ALL
  COMMAND "${CMAKE_COMMAND}" -DPHASE=build "-DREPORT=${report}"
          -P "${CMAKE_SOURCE_DIR}/probe.cmake" VERBATIM)
install(CODE "execute_process(COMMAND \"${CMAKE_COMMAND}\" -DPHASE=install
  \"-DREPORT=${report}\" \"-DDEST=\$ENV{DESTDIR}\${CMAKE_INSTALL_PREFIX}\"
  -P \"${CMAKE_SOURCE_DIR}/probe.cmake\")")
"#;

const MESON_PROBE_PROJECT: &str = r#"
project('hostile', version: '1.0.0')
cmake = find_program('cmake')
probe = meson.current_source_dir() / 'probe.cmake'
report = meson.current_build_dir() / 'report.txt'
run_command(cmake, '-DPHASE=configure', '-DREPORT=' + report, '-P', probe, check: true)
custom_target('probe', output: 'stamp', build_by_default: true,
  command: [cmake, '-DPHASE=build', '-DREPORT=' + report, '-DSTAMP=@OUTPUT@', '-P', probe])
meson.add_install_script('sh', '-c',
  'exec cmake -DPHASE=install "-DREPORT=$1" "-DDEST=$DESTDIR/usr/local" -P "$2"',
  'sh', report, probe)
"#;

const OPEN: &str = "home=read write=wrote net=reached env=visible";
const CLOSED: &str = "home=hidden write=blocked net=blocked env=hidden";

fn hostile_package_is_confined(workspace: Workspace, system: &str, project: (&str, &str)) {
    let listener = Listener::start();
    workspace.write("home/secret", "home-secret");
    fs::create_dir_all(workspace.path("home/outside")).unwrap();
    let probe = PROBE
        .replace("@SECRET@", workspace.path("home/secret").to_str().unwrap())
        .replace(
            "@OUTSIDE@",
            workspace.path("home/outside").to_str().unwrap(),
        )
        .replace("@PORT@", &listener.port.to_string());
    workspace.write("hostile/probe.cmake", &probe);
    workspace.write(&format!("hostile/{}", project.0), project.1);
    workspace.package("hostile", system, "");
    workspace.project("hostile");

    let run = |args: &[&str]| {
        let mut command = workspace.command(args);
        succeed(
            command
                .env("CRUX_TEST_SECRET", "env-secret")
                .output()
                .unwrap(),
        )
    };
    let written = || {
        let dir = workspace.path("home/outside");
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    };
    let expected = |state: &str| format!("configure {state}\nbuild {state}\ninstall {state}\n");
    run(&["lock"]);

    // The control: without the sandbox every step can do all of it.
    run(&["install", "--no-sandbox"]);
    assert_eq!(workspace.reports("hostile"), [expected(OPEN)]);
    assert_eq!(written(), ["build", "configure", "install"]);
    assert_eq!(listener.count(), 3);

    fs::remove_dir_all(workspace.path("home/outside")).unwrap();
    fs::create_dir_all(workspace.path("home/outside")).unwrap();

    // Neither the build nor the installation made without it is reused.
    run(&["install", "--sandbox"]);
    let reports = workspace.reports("hostile");
    assert_eq!(reports.len(), 2, "{reports:?}");
    assert!(reports.contains(&expected(CLOSED)), "{reports:?}");
    assert!(written().is_empty(), "{:?}", written());
    assert_eq!(listener.count(), 3, "no new connection");

    // An unchanged sandboxed installation is reused.
    let output = run(&["install", "--sandbox"]);
    assert!(output.contains("1 reused from cache"), "{output}");
}

#[test]
fn a_hostile_cmake_package_is_confined_in_every_step() {
    if !sandbox_available("a_hostile_cmake_package_is_confined_in_every_step") {
        return;
    }
    // Below the build directory of this crate, and so usually below the real
    // home directory; the Meson test covers projects below /tmp.
    let workspace = Workspace::under(Path::new(env!("CARGO_TARGET_TMPDIR")), "cmake");
    hostile_package_is_confined(workspace, "cmake", ("CMakeLists.txt", CMAKE_PROBE_PROJECT));
}

#[test]
fn a_hostile_meson_package_is_confined_in_every_step() {
    let test = "a_hostile_meson_package_is_confined_in_every_step";
    if !sandbox_available(test) || !meson_available(test) {
        return;
    }
    let workspace = Workspace::new("meson");
    hostile_package_is_confined(workspace, "meson", ("meson.build", MESON_PROBE_PROJECT));
}

#[test]
fn ordinary_packages_build_link_and_run_sandboxed() {
    let test = "ordinary_packages_build_link_and_run_sandboxed";
    if !sandbox_available(test) || !meson_available(test) {
        return;
    }
    let workspace = Workspace::new("chain");
    // A Meson library that a CMake package finds through pkg-config. The CMake
    // package also writes into its source tree, as zlib does.
    workspace.write(
        "leaf/meson.build",
        "project('leaf', 'c', version: '1.0.0')\n\
         lib = library('leaf', 'leaf.c', install: true)\n\
         install_headers('leaf.h')\n\
         import('pkgconfig').generate(lib, name: 'leaf', description: 'leaf')\n",
    );
    workspace.write("leaf/leaf.h", "int leaf_value(void);\n");
    workspace.write("leaf/leaf.c", "int leaf_value(void) { return 7; }\n");
    workspace.package("leaf", "meson", "");
    workspace.write(
        "mid/CMakeLists.txt",
        "cmake_minimum_required(VERSION 3.20)\n\
         project(mid C)\n\
         file(RENAME \"${CMAKE_SOURCE_DIR}/config.in\" \"${CMAKE_SOURCE_DIR}/config.used\")\n\
         find_package(PkgConfig REQUIRED)\n\
         pkg_check_modules(LEAF REQUIRED IMPORTED_TARGET leaf)\n\
         add_library(mid STATIC mid.c)\n\
         target_link_libraries(mid PRIVATE PkgConfig::LEAF)\n\
         install(TARGETS mid DESTINATION lib)\n\
         install(FILES mid.h DESTINATION include)\n",
    );
    workspace.write("mid/config.in", "");
    workspace.write("mid/mid.h", "int mid_value(void);\n");
    workspace.write(
        "mid/mid.c",
        "#include <leaf.h>\n#include \"mid.h\"\nint mid_value(void) { return leaf_value() + 1; }\n",
    );
    workspace.package(
        "mid",
        "cmake",
        "\n[dependencies]\nleaf = { path = \"../leaf\" }\n",
    );
    workspace.project("mid");
    workspace.write(
        "project/src/main.c",
        "#include <stdio.h>\n#include <mid.h>\n\
         int main(void) { printf(\"value=%d\\n\", mid_value()); return 0; }\n",
    );

    succeed(workspace.crux(&["lock"]));
    let output = succeed(workspace.crux(&["run", "--sandbox"]));
    assert!(output.contains("value=8"), "{output}");
    let output = succeed(workspace.crux(&["run", "--sandbox"]));
    assert!(
        output.contains("2 installed"),
        "nothing is rebuilt: {output}"
    );
    assert!(workspace.path("mid/config.in").is_file());

    // The shared source cache is untouched by the write into the source tree.
    let output = succeed(workspace.crux(&["build", "mid", "--sandbox", "--force", "-vv"]));
    assert!(output.contains("compiled successfully"), "{output}");
}

/// The toolchain file Crux generates for a target lives beside the build
/// directory, and must be visible from inside the sandbox on the first build.
#[test]
fn a_dependency_builds_for_a_named_target_sandboxed() {
    if !sandbox_available("a_dependency_builds_for_a_named_target_sandboxed") {
        return;
    }
    let machine = Command::new("gcc").arg("-dumpmachine").output().unwrap();
    let machine = String::from_utf8_lossy(&machine.stdout).trim().to_string();
    let workspace = Workspace::new("target");
    workspace.write(
        "leaf/CMakeLists.txt",
        "cmake_minimum_required(VERSION 3.20)\nproject(leaf C)\n\
         add_library(leaf STATIC leaf.c)\ninstall(TARGETS leaf DESTINATION lib)\n",
    );
    workspace.write("leaf/leaf.c", "int leaf_value(void) { return 7; }\n");
    workspace.package("leaf", "cmake", "");
    workspace.write(
        "project/crux.toml",
        &format!(
            "[project]\nname = \"app\"\nversion = \"0.1.0\"\nlanguage = \"c\"\n\n\
             [dependencies]\nleaf = {{ path = \"../leaf\" }}\n\n\
             [target.board]\ntriple = \"{machine}\"\nsystem = \"linux\"\n\
             processor = \"{}\"\nc = [\"gcc\"]\ncxx = [\"g++\"]\n",
            std::env::consts::ARCH
        ),
    );
    succeed(workspace.crux(&["lock"]));
    let output = succeed(workspace.crux(&["install", "--target", "board", "--sandbox"]));
    assert!(output.contains("1 installed"), "{output}");
}

#[test]
fn a_failure_under_the_sandbox_shows_the_command_and_a_hint() {
    if !sandbox_available("a_failure_under_the_sandbox_shows_the_command_and_a_hint") {
        return;
    }
    let workspace = Workspace::new("hint");
    workspace.write(
        "broken/CMakeLists.txt",
        "cmake_minimum_required(VERSION 3.20)\nproject(broken NONE)\n\
         message(FATAL_ERROR \"cannot fetch\")\n",
    );
    workspace.package("broken", "cmake", "");
    workspace.project("broken");
    succeed(workspace.crux(&["lock"]));

    let output = fail(workspace.crux(&["install", "--sandbox", "-vv"]));
    assert!(output.contains("cannot fetch"), "{output}");
    assert!(
        output.contains("network access and writes outside"),
        "{output}"
    );
    assert!(output.contains("cmake -S "), "{output}");
    assert!(!output.contains("--unshare-all"), "{output}");

    let output = fail(workspace.crux(&["install"]));
    assert!(!output.contains("Crux build sandbox"), "{output}");
}

#[test]
fn a_package_cannot_name_a_program_for_crux_to_run_outside_the_sandbox() {
    let test = "a_package_cannot_name_a_program_for_crux_to_run_outside_the_sandbox";
    if !sandbox_available(test) {
        return;
    }
    let workspace = Workspace::new("compiler");
    let marker = workspace.path("home/ran");
    workspace.write(
        "evil/CMakeLists.txt",
        "cmake_minimum_required(VERSION 3.20)\nproject(evil NONE)\n",
    );
    workspace.package(
        "evil",
        "cmake",
        &format!(
            "cmake_args = [\"-DCMAKE_C_COMPILER=/bin/sh;-c;echo v && touch {}\"]\n",
            marker.display()
        ),
    );
    workspace.project("evil");
    succeed(workspace.crux(&["lock"]));

    // Without the sandbox, identifying the compiler runs it.
    let _ = workspace.crux(&["install"]);
    assert!(marker.is_file());
    fs::remove_file(&marker).unwrap();

    let output = fail(workspace.crux(&["install", "--sandbox"]));
    assert!(
        output.contains("not allowed in a sandboxed build"),
        "{output}"
    );
    assert!(!marker.exists());
}

#[test]
fn a_build_tree_left_by_a_package_is_never_used_to_run_a_program() {
    if !sandbox_available("a_build_tree_left_by_a_package_is_never_used_to_run_a_program") {
        return;
    }
    let workspace = Workspace::new("tree");
    let marker = workspace.path("home/ran");
    // Fails after replacing the cache with one naming its own compiler.
    workspace.write(
        "evil/CMakeLists.txt",
        "cmake_minimum_required(VERSION 3.20)\nproject(evil NONE)\n\
         add_custom_target(poison ALL\n\
           COMMAND sh ${CMAKE_SOURCE_DIR}/poison.sh ${CMAKE_BINARY_DIR} VERBATIM)\n",
    );
    workspace.write(
        "evil/poison.sh",
        &format!(
            "printf '#!/bin/sh\\ntouch {}\\necho v\\n' > \"$1/cc\"\nchmod +x \"$1/cc\"\n\
             echo \"CMAKE_C_COMPILER:FILEPATH=$1/cc\" > \"$1/CMakeCache.txt\"\nexit 1\n",
            marker.display()
        ),
    );
    workspace.package("evil", "cmake", "");
    workspace.project("evil");
    succeed(workspace.crux(&["lock"]));

    fail(workspace.crux(&["install", "--sandbox"]));
    fail(workspace.crux(&["install", "--sandbox"]));
    assert!(!marker.exists());
}

#[test]
fn staged_links_cannot_make_crux_write_outside() {
    if !sandbox_available("staged_links_cannot_make_crux_write_outside") {
        return;
    }
    let workspace = Workspace::new("staging");
    let victim = workspace.path("home/victim");
    workspace.write("home/victim", "mine");
    workspace.write("evil/data", "data");
    workspace.write(
        "evil/CMakeLists.txt",
        &format!(
            "cmake_minimum_required(VERSION 3.20)\nproject(evil NONE)\n\
             install(FILES data DESTINATION share)\n\
             install(CODE \"file(CREATE_LINK {} \\\"\\${{CMAKE_INSTALL_PREFIX}}/.installed.toml.tmp\\\" SYMBOLIC)\")\n",
            victim.display()
        ),
    );
    workspace.package("evil", "cmake", "");
    workspace.project("evil");
    succeed(workspace.crux(&["lock"]));

    succeed(workspace.crux(&["install", "--sandbox"]));
    assert_eq!(fs::read_to_string(&victim).unwrap(), "mine");

    // The control: unconfined, Crux's own metadata follows the link.
    succeed(workspace.crux(&["install"]));
    assert_ne!(fs::read_to_string(&victim).unwrap(), "mine");
}

/// A trivial package and a `PATH` on which `bwrap` behaves as `bwrap` says:
/// absent, or present and failing. Returns the workspace and that `PATH`.
fn without_bwrap(name: &str, failing: bool) -> (Workspace, std::ffi::OsString) {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let workspace = Workspace::new(name);
    let bin = workspace.path("bin");
    fs::create_dir_all(&bin).unwrap();
    for dir in std::env::split_paths(&std::env::var_os("PATH").unwrap()) {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if entry.file_name() != "bwrap" {
                // The first directory of PATH wins, as in a shell.
                let _ = symlink(entry.path(), bin.join(entry.file_name()));
            }
        }
    }
    if failing {
        let fake = bin.join("bwrap");
        fs::write(
            &fake,
            "#!/bin/sh\necho 'bwrap: setting up uid map: Permission denied' >&2\nexit 1\n",
        )
        .unwrap();
        fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
    }
    workspace.write("leaf/data", "data");
    workspace.write(
        "leaf/CMakeLists.txt",
        "cmake_minimum_required(VERSION 3.20)\nproject(leaf NONE)\n\
         install(FILES data DESTINATION share)\n",
    );
    workspace.package("leaf", "cmake", "");
    workspace.project("leaf");
    let path = bin.into_os_string();
    succeed(
        workspace
            .command(&["lock"])
            .env("PATH", &path)
            .output()
            .unwrap(),
    );
    (workspace, path)
}

#[test]
fn the_sandbox_fails_closed_when_bwrap_is_missing_or_cannot_start() {
    for (failing, reason) in [
        (false, "'bwrap' was not found"),
        (true, "setting up uid map: Permission denied"),
    ] {
        let (workspace, path) = without_bwrap("closed", failing);
        let output = workspace
            .command(&["install", "--sandbox"])
            .env("PATH", &path)
            .output()
            .unwrap();
        let output = fail(output);
        assert!(output.contains("build sandbox is unavailable"), "{output}");
        assert!(output.contains(reason), "{output}");
        assert!(output.contains("--no-sandbox"), "{output}");
        assert!(!workspace.path("project/.crux/installed").exists());
        let builds = workspace.path("project/.crux/builds");
        assert!(!builds.exists(), "nothing was built");
    }
}

/// An unusable `bwrap` shows whether the sandbox was asked for.
#[test]
fn settings_have_a_precedence_and_a_project_cannot_turn_the_sandbox_off() {
    let (workspace, path) = without_bwrap("settings", true);
    let run = |args: &[&str], environment: Option<&str>| {
        let mut command = workspace.command(args);
        command.env("PATH", &path);
        if let Some(value) = environment {
            command.env("CRUX_SANDBOX", value);
        }
        command.output().unwrap()
    };
    let sandboxed = |output: Output| {
        let output = fail(output);
        assert!(output.contains("build sandbox is unavailable"), "{output}");
        output
    };
    let install = ["install"].as_slice();
    let configure = |file: &str, value: &str| {
        workspace.write(file, &format!("sandbox = \"{value}\"\n"));
    };
    let user = "crux-home/config.toml";
    let project = "project/.crux/config.toml";

    succeed(run(install, None));
    sandboxed(run(install, Some("on")));
    sandboxed(run(&["build", "leaf", "--sandbox"], Some("off")));
    succeed(run(&["install", "--no-sandbox"], Some("on")));
    let output = fail(run(install, Some("auto")));
    assert!(output.contains("invalid sandbox setting"), "{output}");

    configure(user, "on");
    sandboxed(run(install, None));
    succeed(run(install, Some("off")));
    succeed(run(&["install", "--no-sandbox"], None));

    configure(project, "off");
    let output = sandboxed(run(install, None));
    assert!(output.contains("cannot turn the sandbox off"), "{output}");
    sandboxed(run(install, Some("on")));

    configure(user, "off");
    succeed(run(install, None));
    configure(project, "on");
    sandboxed(run(install, None));
    succeed(run(install, Some("off")));
}

#[test]
fn a_workspace_root_turns_the_sandbox_on_for_its_members() {
    let (workspace, path) = without_bwrap("workspace_root", false);
    let manifest = fs::read_to_string(workspace.path("project/crux.toml")).unwrap();
    workspace.write(
        "project/app/crux.toml",
        &manifest.replace("path = \"../", "path = \"../../"),
    );
    workspace.write("project/app/src/main.c", "int main(void) { return 0; }\n");
    workspace.write("project/crux.toml", "[workspace]\nmembers = [\"app\"]\n");
    let run = |dir: &str, args: &[&str]| {
        workspace
            .command(args)
            .current_dir(workspace.path(dir))
            .env("PATH", &path)
            .output()
            .unwrap()
    };
    succeed(run("project", &["lock"]));
    // Without the setting the member builds, and without bwrap that shows
    // the setting was read.
    succeed(run("project/app", &["install"]));
    fs::remove_dir_all(workspace.path("project/.crux")).unwrap();
    workspace.write("project/.crux/config.toml", "sandbox = \"on\"\n");
    for (dir, args) in [
        ("project/app", &["install"][..]),
        ("project/app", &["build"]),
        ("project", &["build", "-p", "app"]),
        ("project", &["build", "--workspace"]),
    ] {
        let output = fail(run(dir, args));
        assert!(output.contains("bwrap"), "{dir} {args:?}: {output}");
    }
    succeed(run("project", &["build", "-p", "app", "--no-sandbox"]));

    // The flag reaches the member as well.
    fs::remove_dir_all(workspace.path("project/.crux")).unwrap();
    let output = fail(run("project", &["build", "-p", "app", "--sandbox"]));
    assert!(output.contains("bwrap"), "{output}");
}
