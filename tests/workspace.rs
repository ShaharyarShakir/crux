//! Workspaces: shared resolution, lockfile and `.crux`. Offline: registries and
//! packages are created in temporary directories.

mod common;

use common::{configure_registry, init_fixture_registry};
use crux::lock::Lockfile;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

static COUNTER: AtomicUsize = AtomicUsize::new(1);

/// A temporary directory holding a registry, a cache and a workspace `ws`.
struct Fixture {
    base: PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

impl Fixture {
    fn new(prefix: &str) -> Self {
        let id = COUNTER.fetch_add(1, Ordering::SeqCst);
        let base = std::env::temp_dir().join(format!(
            "crux_workspace_{prefix}_{}_{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("ws")).unwrap();
        init_fixture_registry(&base.join("registry"));
        Self { base }
    }

    fn write(&self, path: &str, content: &str) {
        let path = self.base.join("ws").join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn path(&self, path: &str) -> PathBuf {
        self.base.join("ws").join(path)
    }

    fn read(&self, path: &str) -> String {
        fs::read_to_string(self.path(path)).unwrap()
    }

    fn crux(&self, dir: &str, args: &[&str]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_crux"));
        configure_registry(
            &mut command,
            &self.base.join("registry"),
            &self.base.join("config.toml"),
        );
        command
            .env("CRUX_HOME", self.base.join("home"))
            .env("CRUX_CACHE_DIR", self.base.join("cache"))
            .args(args)
            .current_dir(self.path(dir))
            .output()
            .unwrap()
    }

    fn ok(&self, dir: &str, args: &[&str]) -> String {
        let output = self.crux(dir, args);
        assert!(
            output.status.success(),
            "crux {args:?} in '{dir}' failed\nstdout:\n{}\nstderr:\n{}",
            text(&output.stdout),
            text(&output.stderr)
        );
        text(&output.stdout)
    }

    /// Runs a command that must fail and returns what it wrote to stderr.
    fn fails(&self, dir: &str, args: &[&str]) -> String {
        let output = self.crux(dir, args);
        assert!(
            !output.status.success(),
            "crux {args:?} in '{dir}' succeeded\nstdout:\n{}",
            text(&output.stdout)
        );
        text(&output.stderr)
    }

    fn lockfile(&self) -> Lockfile {
        Lockfile::load_from_path(&self.path("crux.lock")).unwrap()
    }

    fn sources(&self) -> Vec<String> {
        self.lockfile()
            .packages
            .iter()
            .map(|p| format!("{} {}", p.name, p.source))
            .collect()
    }

    /// A `[project]` member with dependencies from the registry.
    fn app(&self, path: &str, name: &str, dependencies: &str) {
        self.write(
            &format!("{path}/crux.toml"),
            &format!(
                "[project]\nname = \"{name}\"\nversion = \"0.1.0\"\nlanguage = \"c\"\n\n\
                 [dependencies]\n{dependencies}"
            ),
        );
        self.write(
            &format!("{path}/src/main.c"),
            "int main(void) { return 0; }\n",
        );
    }

    /// A library that is both a member and an installable path package.
    fn library(&self, path: &str, name: &str, dependencies: &str) {
        for (file, section) in [("crux.toml", "package"), ("package.toml", "package")] {
            let build = if file == "package.toml" {
                "[build]\nsystem = \"cmake\"\n\n"
            } else {
                ""
            };
            self.write(
                &format!("{path}/{file}"),
                &format!(
                    "[{section}]\nname = \"{name}\"\nversion = \"1.0.0\"\n\n{build}\
                     [dependencies]\n{dependencies}"
                ),
            );
        }
        self.write(
            &format!("{path}/include/{name}.h"),
            &format!("int {name}_value(void);\n"),
        );
        self.write(
            &format!("{path}/src/lib.c"),
            &format!("int {name}_value(void) {{ return 42; }}\n"),
        );
        self.write(
            &format!("{path}/CMakeLists.txt"),
            &format!(
                "cmake_minimum_required(VERSION 3.16)\nproject({name} LANGUAGES C)\n\
                 add_library({name} STATIC src/lib.c)\n\
                 target_include_directories({name} PUBLIC include)\n\
                 install(TARGETS {name} ARCHIVE DESTINATION lib)\n\
                 install(FILES include/{name}.h DESTINATION include)\n"
            ),
        );
    }

    /// An application that calls into the library `util`.
    fn app_using_util(&self, path: &str, name: &str) {
        self.app(path, name, "util = { workspace = true }\n");
        self.write(
            &format!("{path}/src/main.c"),
            &format!(
                "#include <stdio.h>\n#include <util.h>\n\n\
                 int main(void) {{ printf(\"{name}=%d\\n\", util_value()); return 0; }}\n"
            ),
        );
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// A virtual root with two applications.
fn two_apps(prefix: &str, server: &str, client: &str) -> Fixture {
    let ws = Fixture::new(prefix);
    ws.write("crux.toml", "[workspace]\nmembers = [\"apps/*\"]\n");
    ws.app("apps/server", "server", server);
    ws.app("apps/client", "client", client);
    ws
}

#[test]
fn root_and_members_share_one_lockfile() {
    let ws = two_apps("shared_lock", "fmt = \"^11\"\n", "zlib = \"^1.2\"\n");

    let out = ws.ok("", &["lock"]);
    assert!(out.contains("workspace (2 members)"), "{out}");
    let bytes = ws.read("crux.lock");
    let names: Vec<_> = ws
        .lockfile()
        .packages
        .iter()
        .map(|p| format!("{} {}", p.name, p.version))
        .collect();
    assert_eq!(names, ["fmt 11.1.1", "zlib 1.3.1"]);

    for dir in ["apps/server", "apps/client"] {
        ws.ok(dir, &["lock"]);
        assert_eq!(ws.read("crux.lock"), bytes);
        assert!(!ws.path(dir).join("crux.lock").exists());
        assert!(ws.ok(dir, &["lock", "--check"]).contains("Status: Valid"));
    }
    ws.ok("", &["lock", "-p", "client"]);
    assert_eq!(ws.read("crux.lock"), bytes);

    // Editing one member makes the shared lockfile stale everywhere.
    ws.app("apps/client", "client", "openssl = \"^3\"\n");
    ws.fails("apps/server", &["lock", "--check"]);
    ws.ok("apps/server", &["lock"]);
    ws.ok("", &["lock", "--check"]);

    let all = ws.ok("", &["resolve"]);
    assert!(
        all.contains("fmt 11.1.1") && all.contains("openssl 3.4.0"),
        "{all}"
    );
    let server = ws.ok("apps/server", &["resolve"]);
    assert!(server.contains("fmt 11.1.1"), "{server}");
    assert!(!server.contains("openssl"), "{server}");
    let client = ws.ok("", &["resolve", "--package=client"]);
    assert!(
        client.contains("zlib 1.3.1") && !client.contains("fmt"),
        "{client}"
    );
    assert_eq!(ws.ok("apps/server", &["resolve", "--workspace"]), all);
}

#[test]
fn a_member_lockfile_is_ignored_and_left_alone() {
    let ws = two_apps("member_lock", "fmt = \"^11\"\n", "");
    ws.write("apps/server/crux.lock", "not even toml\n");

    for dir in ["", "apps/server"] {
        let output = ws.crux(dir, &["lock"]);
        assert!(output.status.success(), "{}", text(&output.stderr));
        assert!(
            text(&output.stderr).contains("warning: ignoring 'apps/server/crux.lock'"),
            "{}",
            text(&output.stderr)
        );
    }
    assert_eq!(ws.read("apps/server/crux.lock"), "not even toml\n");
}

#[test]
fn incompatible_members_are_reported_by_name() {
    let ws = two_apps("conflict", "fmt = \"^11\"\n", "fmt = \"^10\"\n");
    let err = ws.fails("", &["lock"]);
    assert!(
        err.contains("conflicting version requirements for package 'fmt'"),
        "{err}"
    );
    assert!(err.contains("client 0.1.0 requires ^10"), "{err}");
    assert!(err.contains("server 0.1.0 requires ^11"), "{err}");
    assert!(!ws.path("crux.lock").exists());

    // Also through a transitive requirement.
    ws.app("apps/client", "client", "spdlog = \"=1.12.0\"\n");
    let err = ws.fails("apps/server", &["lock"]);
    assert!(err.contains("server 0.1.0 requires ^11"), "{err}");
    assert!(err.contains("spdlog 1.12.0 requires ^10"), "{err}");
}

#[test]
fn members_must_agree_on_a_dependency_source() {
    let ws = two_apps(
        "sources",
        "util = { path = \"../../libs/a\" }\n",
        "util = { path = \"../../libs/b\" }\n",
    );
    let err = ws.fails("", &["lock"]);
    assert!(
        err.contains("conflicting sources for dependency 'util'"),
        "{err}"
    );
    assert!(err.contains("member 'client' uses path+libs/b"), "{err}");
    assert!(err.contains("member 'server' uses path+libs/a"), "{err}");
}

#[test]
fn members_inherit_workspace_dependencies() {
    let ws = two_apps("inherit", "fmt = { workspace = true }\n", "");
    ws.write(
        "crux.toml",
        "[workspace]\nmembers = [\"apps/*\"]\n\n[workspace.dependencies]\nfmt = \"^10\"\n",
    );
    ws.ok("", &["lock"]);
    assert_eq!(ws.lockfile().packages[0].version.to_string(), "10.0.0");
    assert!(ws.ok("apps/server", &["check"]).contains("fmt      ^10"));

    ws.app(
        "apps/client",
        "client",
        "fmt = { workspace = true, version = \"^10\" }\n",
    );
    let err = ws.fails("", &["lock"]);
    assert!(err.contains("member 'apps/client'"), "{err}");
    assert!(err.contains("with no other field"), "{err}");

    ws.app("apps/client", "client", "fmt = { workspace = false }\n");
    assert!(ws.fails("", &["lock"]).contains("with no other field"));

    ws.app("apps/client", "client", "zlib = { workspace = true }\n");
    let err = ws.fails("", &["lock"]);
    assert!(err.contains("not in [workspace.dependencies]"), "{err}");

    // Outside a workspace there is nothing to inherit from.
    let alone = Fixture::new("inherit_alone");
    alone.app(".", "alone", "fmt = { workspace = true }\n");
    let err = alone.fails("", &["lock"]);
    assert!(err.contains("is not a workspace member"), "{err}");
}

#[test]
fn globs_exclusions_and_unlisted_directories() {
    let ws = Fixture::new("globs");
    ws.write(
        "crux.toml",
        "[project]\nname = \"top\"\nversion = \"0.1.0\"\nlanguage = \"c\"\n\n\
         [workspace]\nmembers = [\"libs/*\", \"apps/one\", \"missing/*\"]\nexclude = [\"libs/old\"]\n",
    );
    ws.app("libs/b", "beta", "");
    ws.app("libs/a", "alpha", "fmt = \"^11\"\n");
    ws.app("libs/old", "old", "fmt = \"^10\"\n");
    ws.app("libs/.hidden", "hidden", "fmt = \"^10\"\n");
    ws.write("libs/notes/README.md", "no manifest here\n");
    ws.app("apps/one", "one", "");
    ws.app("apps/two", "two", "zlib = \"^1\"\n");

    let out = ws.ok("", &["check", "--workspace"]);
    let members: Vec<_> = out.lines().filter(|l| l.starts_with("Member ")).collect();
    assert_eq!(
        members,
        [
            "Member 'top' (.)",
            "Member 'one' (apps/one)",
            "Member 'alpha' (libs/a)",
            "Member 'beta' (libs/b)",
        ]
    );
    // The root is a member, so it is the default at the root.
    assert!(!ws.ok("", &["check"]).contains("Member "));

    // Excluded and unlisted projects are on their own, as before.
    for dir in ["libs/old", "apps/two"] {
        ws.ok(dir, &["lock"]);
        assert!(ws.path(dir).join("crux.lock").is_file());
        assert!(!ws.path("crux.lock").exists());
        let err = ws.fails(dir, &["lock", "--workspace"]);
        assert!(err.contains("need a workspace"), "{err}");
    }
}

#[test]
fn invalid_workspaces_are_rejected() {
    let ws = Fixture::new("invalid");
    ws.app("a", "a", "");
    ws.app("b", "b", "");
    let root = |body: &str| ws.write("crux.toml", body);
    let members = |list: &str| root(&format!("[workspace]\nmembers = {list}\n"));
    let rejected = |expected: &str| {
        let err = ws.fails("", &["check"]);
        assert!(err.contains(expected), "expected '{expected}' in: {err}");
    };

    members("[\"/etc\"]");
    rejected("absolute paths are not allowed");
    members("[\"../ws/a\"]");
    rejected("'..' is not allowed");
    members("[\"a/*/b\"]");
    rejected("whole final '*'");
    members("[\"a*\"]");
    rejected("whole final '*'");
    members("[\"\"]");
    rejected("it is empty");
    members("[\"a$b\"]");
    rejected("character that is not allowed");
    members("[\"nowhere\"]");
    rejected("member 'nowhere' cannot be read");
    members("[\"a/src\"]");
    rejected("has no crux.toml");
    members("[\"a\", \"./a/\"]");
    rejected("is listed twice");
    members("[]");
    rejected("the workspace has no members");
    members("[\".\"]");
    rejected("no [project] or [package] section");
    members("[\"a\"]\nmember = []");
    rejected("invalid [workspace]");
    root("[workspace]\nmembers = [\"a\"]\n\n[dependencies]\n");
    rejected("cannot declare 'dependencies'");
    root("[workspace]\nmembers = [\"a\"]\nexclude = [\"../x\"]\n");
    rejected("'..' is not allowed");
    root("[workspace]\nmembers = [\"a\"]\n[workspace.dependencies]\nfmt = { workspace = true }\n");
    rejected("unknown field 'workspace'");
    root("[workspace\nmembers = []\n");
    assert!(ws.fails("a", &["lock"]).contains("failed to parse"));
    assert!(!ws.path("a/crux.lock").exists());

    members("[\"a\", \"b\"]");
    ws.app("b", "a", "");
    rejected("are both named 'a'");

    ws.write(
        "b/crux.toml",
        "[project]\nname = \"b\"\nversion = \"0.1.0\"\n\n[workspace]\nmembers = []\n",
    );
    rejected("nested workspaces are not supported");
    assert!(ws.fails("b", &["check"]).contains("nested workspaces"));
}

#[cfg(unix)]
#[test]
fn members_cannot_leave_the_root_or_repeat_it_through_links() {
    use std::os::unix::fs::symlink;
    let ws = Fixture::new("links");
    ws.app("a", "a", "");
    let outside = ws.base.join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(
        outside.join("crux.toml"),
        "[package]\nname = \"outside\"\nversion = \"1.0.0\"\n",
    )
    .unwrap();
    symlink(&outside, ws.path("escape")).unwrap();

    ws.write("crux.toml", "[workspace]\nmembers = [\"escape\"]\n");
    assert!(
        ws.fails("", &["check"])
            .contains("outside the workspace root")
    );
    ws.write("crux.toml", "[workspace]\nmembers = [\"*\"]\n");
    assert!(
        ws.fails("", &["check"])
            .contains("outside the workspace root")
    );
    symlink("a", ws.path("again")).unwrap();
    ws.write("crux.toml", "[workspace]\nmembers = [\"a\", \"again\"]\n");
    assert!(ws.fails("", &["check"]).contains("are the same directory"));

    // A manifest that is itself a link out of the root.
    fs::create_dir_all(ws.path("m")).unwrap();
    symlink(outside.join("crux.toml"), ws.path("m/crux.toml")).unwrap();
    ws.write("crux.toml", "[workspace]\nmembers = [\"m\"]\n");
    assert!(
        ws.fails("", &["check"])
            .contains("outside the workspace root")
    );
}

#[test]
fn member_selection_errors_list_the_members() {
    let ws = two_apps("selection", "", "");
    for args in [&["run"][..], &["add", "fmt"], &["remove", "fmt"]] {
        let err = ws.fails("", args);
        assert!(
            err.contains("use -p <member> (members: client, server)"),
            "{err}"
        );
    }
    let err = ws.fails("", &["build", "-p", "nope"]);
    assert!(
        err.contains("no workspace member named 'nope' (members: client, server)"),
        "{err}"
    );
    assert!(
        ws.fails("", &["run", "--workspace"])
            .contains("runs one member")
    );
    assert!(
        ws.fails("apps/server", &["add", "fmt", "--workspace"])
            .contains("edits one member")
    );
    assert!(
        ws.fails("", &["check", "-p", "client", "--workspace"])
            .contains("cannot be combined")
    );
}

#[test]
fn path_dependencies_are_recorded_from_the_root() {
    let ws = Fixture::new("paths");
    ws.write(
        "crux.toml",
        "[workspace]\nmembers = [\"apps/server\", \"tools/deep/er/gen\", \"libs/*\"]\n\n\
         [workspace.dependencies]\ncore = { path = \"libs/core\" }\n",
    );
    ws.library("libs/core", "core", "");
    ws.library("libs/util", "util", "core = { path = \"../core\" }\n");
    ws.app(
        "apps/server",
        "server",
        "util = { path = \"../../libs/util\" }\n",
    );
    ws.app(
        "tools/deep/er/gen",
        "gen",
        "util = { path = \"../../../../libs/util\" }\ncore = { workspace = true }\n",
    );

    ws.ok("", &["lock"]);
    assert_eq!(ws.sources(), ["core path+libs/core", "util path+libs/util"]);
    let bytes = ws.read("crux.lock");
    for dir in ["apps/server", "tools/deep/er/gen", "libs/util"] {
        ws.ok(dir, &["lock"]);
        assert_eq!(ws.read("crux.lock"), bytes, "from {dir}");
        ws.ok(dir, &["lock", "--check"]);
    }
    assert!(!bytes.contains(ws.base.to_str().unwrap()), "{bytes}");

    // Members may require different versions of one path package.
    ws.app(
        "apps/server",
        "server",
        "util = { path = \"../../libs/util\", version = \"^2\" }\n",
    );
    let err = ws.fails("", &["lock"]);
    assert!(
        err.contains("conflicting version requirements for package 'util'"),
        "{err}"
    );
    assert!(err.contains("server 0.1.0 requires ^2"), "{err}");
    assert!(err.contains("gen 0.1.0 requires *"), "{err}");
}

#[test]
fn a_dependency_shared_by_two_members_is_built_once() {
    let ws = Fixture::new("build");
    ws.write(
        "crux.toml",
        "[workspace]\nmembers = [\"apps/*\", \"libs/*\"]\n\n\
         [workspace.dependencies]\nutil = { path = \"libs/util\" }\n",
    );
    ws.library("libs/util", "util", "");
    ws.app_using_util("apps/client", "client");
    ws.app_using_util("apps/server", "server");

    let out = ws.ok("", &["build"]);
    assert!(
        out.contains("Building member 'client' (apps/client)"),
        "{out}"
    );
    assert!(
        out.contains("Building member 'server' (apps/server)"),
        "{out}"
    );
    assert_eq!(out.matches("[installed] util 1.0.0").count(), 1, "{out}");
    for member in ["client", "server"] {
        let exe = format!(".crux/members/{member}/build/debug/{member}");
        assert!(ws.path(&exe).is_file(), "{out}");
        assert!(out.contains(&exe), "{out}");
        let run = Command::new(ws.path(&exe)).output().unwrap();
        assert_eq!(text(&run.stdout), format!("{member}=42\n"));
        assert!(!ws.path(&format!("apps/{member}/.crux")).exists());
        assert!(!ws.path(&format!("apps/{member}/crux.lock")).exists());
    }
    let installs = fs::read_dir(ws.path(".crux/installed/util/1.0.0"))
        .unwrap()
        .filter(|e| e.as_ref().unwrap().path().is_dir())
        .count();
    assert_eq!(installs, 1);

    let out = ws.ok("apps/server", &["build"]);
    assert!(out.contains("Dependencies:  1 installed"), "{out}");
    assert!(!out.contains("Building member"), "{out}");
    let out = ws.ok("", &["run", "-p", "client"]);
    assert!(out.contains("client=42"), "{out}");
    assert!(ws.ok("apps/server", &["run"]).contains("server=42"));

    let out = ws.ok("", &["install", "--profile", "debug", "--locked"]);
    assert!(out.contains("[cached]    util 1.0.0"), "{out}");

    // Consumer integration: the root's file covers the lockfile, a member's
    // file is its own.
    ws.ok(
        "",
        &["integrate", "cmake", "--profile", "debug", "--locked"],
    );
    assert!(ws.path(".crux/cmake/CruxDependencies.cmake").is_file());
    ws.ok("apps/server", &["integrate", "cmake", "--profile", "debug"]);
    let generated = ws.read(".crux/members/server/cmake/CruxDependencies.cmake");
    assert!(generated.contains("/../../../.."), "{generated}");
}

#[test]
fn a_fresh_build_locks_before_a_library_that_sorts_first() {
    let ws = Fixture::new("library_first");
    ws.write(
        "crux.toml",
        "[workspace]\nmembers = [\"a-lib\", \"z-app\"]\n",
    );
    ws.library("a-lib", "util", "");
    ws.app("z-app", "app", "util = { path = \"../a-lib\" }\n");

    let out = ws.ok("", &["build"]);
    assert!(out.contains("resolving dependencies"), "{out}");
    assert!(ws.path(".crux/members/app/build/debug/app").is_file());
}

#[test]
fn a_member_only_installs_what_it_depends_on() {
    let ws = Fixture::new("scoped");
    ws.write("crux.toml", "[workspace]\nmembers = [\"apps/*\"]\n");
    ws.library("libs/util", "util", "");
    ws.app(
        "apps/client",
        "client",
        "util = { path = \"../../libs/util\" }\n",
    );
    // The fixture registry's packages cannot be downloaded or built.
    ws.app("apps/server", "server", "fmt = \"^11\"\n");

    ws.ok("apps/client", &["build"]);
    assert!(ws.path(".crux/installed/util").is_dir());
    assert!(!ws.path(".crux/installed/fmt").exists());
    assert_eq!(ws.lockfile().packages.len(), 2);
}

#[test]
fn a_root_member_keeps_its_build_directory() {
    let ws = Fixture::new("root_member");
    ws.write(
        "crux.toml",
        "[project]\nname = \"top\"\nversion = \"0.1.0\"\nlanguage = \"c\"\n\n\
         [workspace]\nmembers = [\"libs/*\"]\n",
    );
    ws.write("src/main.c", "int main(void) { return 0; }\n");
    ws.app("libs/tool", "tool", "");

    ws.ok("", &["build"]);
    assert!(ws.path(".crux/build/debug/top").is_file());
    assert!(!ws.path(".crux/members").exists());
    ws.ok("", &["run"]);
    ws.ok("", &["build", "--workspace"]);
    assert!(ws.path(".crux/members/tool/build/debug/tool").is_file());
}

#[test]
fn add_and_remove_edit_the_member_and_the_root_lockfile() {
    let ws = two_apps("edit", "", "zlib = \"^1.3\"\n");
    ws.library("libs/util", "util", "");
    let client = ws.read("apps/client/crux.toml");
    ws.ok("", &["lock"]);
    // `add` installs the member's packages, which leaves out client's zlib.
    ws.ok("apps/server", &["add", "util", "--path", "../../libs/util"]);
    assert!(
        ws.read("apps/server/crux.toml")
            .contains("util = { path = \"../../libs/util\" }")
    );
    assert_eq!(ws.read("apps/client/crux.toml"), client);
    assert_eq!(
        ws.sources(),
        ["util path+libs/util", "zlib registry+default"]
    );
    assert!(!ws.path("apps/server/crux.lock").exists());
    ws.ok("", &["lock", "--check"]);

    ws.ok("", &["remove", "util", "-p", "server"]);
    assert!(!ws.read("apps/server/crux.toml").contains("util"));
    assert_eq!(ws.sources(), ["zlib registry+default"]);

    // A conflict with another member changes nothing.
    let server = ws.read("apps/server/crux.toml");
    let lock = ws.read("crux.lock");
    let err = ws.fails("apps/server", &["add", "zlib@=1.2.11"]);
    assert!(err.contains("client 0.1.0 requires ^1.3"), "{err}");
    assert!(err.contains("server 0.1.0 requires =1.2.11"), "{err}");
    assert_eq!(ws.read("apps/server/crux.toml"), server);
    assert_eq!(ws.read("crux.lock"), lock);
}

#[test]
fn a_failed_lockfile_write_restores_the_member_manifest() {
    let ws = two_apps("rollback", "", "");
    ws.library("libs/util", "util", "");
    // A directory in the lockfile's place makes its atomic rename fail.
    ws.write("crux.lock/occupied", "x");
    let server = ws.read("apps/server/crux.toml");

    let err = ws.fails("apps/server", &["add", "util", "--path", "../../libs/util"]);
    assert!(err.contains("crux.toml was restored"), "{err}");
    assert_eq!(ws.read("apps/server/crux.toml"), server);
    assert!(Path::new(&ws.path("crux.lock")).is_dir());
}

#[cfg(unix)]
#[test]
fn a_member_builds_for_its_own_target() {
    use std::os::unix::fs::PermissionsExt;
    let ws = Fixture::new("target");
    ws.write("crux.toml", "[workspace]\nmembers = [\"apps/*\"]\n");
    ws.library("libs/util", "util", "");

    // A stand-in cross compiler: the host's, reporting another triple.
    for (name, real) in [("fake-gcc", "gcc"), ("fake-g++", "g++")] {
        ws.write(
            name,
            &format!(
                "#!/bin/sh\ncase \"$1\" in\n  -dumpmachine) echo fake-none-eabi; exit 0 ;;\n  \
                 --version) echo '{name} (GCC) 1.0.0'; exit 0 ;;\nesac\nexec {real} \"$@\"\n"
            ),
        );
        fs::set_permissions(ws.path(name), fs::Permissions::from_mode(0o755)).unwrap();
    }
    ws.app(
        "apps/board",
        "board",
        "util = { path = \"../../libs/util\" }\n",
    );
    let manifest = ws.read("apps/board/crux.toml");
    ws.write(
        "apps/board/crux.toml",
        &format!(
            "{manifest}\n[target.fake]\ntriple = \"fake-none-eabi\"\nsystem = \"linux\"\n\
             processor = \"{}\"\nc = [\"../../fake-gcc\"]\ncxx = [\"../../fake-g++\"]\n",
            std::env::consts::ARCH
        ),
    );

    ws.ok("", &["build", "-p", "board", "--target", "fake"]);
    let state = ".crux/members/board/targets/fake";
    assert!(ws.path(&format!("{state}/build/debug/board")).is_file());
    assert!(ws.path(&format!("{state}/installed/util")).is_dir());
    assert!(!ws.path(".crux/installed").exists());
    ws.ok("apps/board", &["run", "--target", "fake"]);
    ws.ok(
        "apps/board",
        &[
            "integrate",
            "cmake",
            "--target",
            "fake",
            "--profile",
            "debug",
        ],
    );
    let generated = ws.read(&format!("{state}/cmake/CruxDependencies.cmake"));
    assert!(generated.contains(state), "{generated}");
}
