//! Meson package builds, end to end through the `crux` binary with local
//! path packages. Tests are skipped, and say so, when Meson 1.10+ and
//! Ninja 1.13+ are not installed. CI sets `CRUX_REQUIRE_MESON_TESTS` so a
//! missing or outdated tool fails instead of producing a silent skip.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn tool_at_least(tool: &str, minimum: (u32, u32)) -> bool {
    let Ok(output) = Command::new(tool).arg("--version").output() else {
        return false;
    };
    let text = String::from_utf8_lossy(&output.stdout);
    let mut parts = text.trim().split('.');
    let mut next = || parts.next()?.parse::<u32>().ok();
    matches!((next(), next()), (Some(major), Some(minor)) if (major, minor) >= minimum)
}

fn tools_available(test: &str) -> bool {
    let available = tool_at_least("meson", (1, 10)) && tool_at_least("ninja", (1, 13));
    if !available {
        let reason = "needs Meson >= 1.10 and Ninja >= 1.13";
        if std::env::var_os("CRUX_REQUIRE_MESON_TESTS").is_some() {
            panic!("Meson integration test '{test}' cannot run: {reason}");
        }
        eprintln!("SKIPPED {test}: {reason}");
    }
    available
}

struct Workspace {
    root: PathBuf,
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

const DEFINITION: &str =
    "[package]\nname = \"NAME\"\nversion = \"1.0.0\"\n\n[build]\nsystem = \"meson\"\n";

impl Workspace {
    /// An empty workspace without preconfigured packages or project.
    fn empty(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "crux_meson_{name}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        Self { root }
    }

    /// A workspace populated from an explicit set of `(relative path, contents)`.
    fn custom(name: &str, files: &[(&str, &str)]) -> Self {
        let workspace = Self::empty(name);
        for (path, content) in files {
            workspace.write(path, content);
        }
        workspace
    }

    /// A C application depending on the Meson library `mid`, which needs the
    /// Meson library `leaf`.
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "crux_meson_{name}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let workspace = Self { root };

        workspace.write(
            "leaf/meson.build",
            "project('leaf', 'c', version: '1.0.0')\n\
             lib = library('leaf', 'leaf.c', install: true)\n\
             install_headers('leaf.h')\n\
             import('pkgconfig').generate(lib, name: 'leaf', description: 'leaf')\n",
        );
        workspace.write("leaf/leaf.h", "int leaf_value(void);\n");
        workspace.set_leaf_value(7);
        workspace.write("leaf/package.toml", &DEFINITION.replace("NAME", "leaf"));

        workspace.write(
            "mid/meson.build",
            "project('mid', 'c', version: '1.0.0')\n\
             library('mid', 'mid.c', dependencies: dependency('leaf'), install: true)\n\
             install_headers('mid.h')\n",
        );
        workspace.write("mid/mid.h", "int mid_value(void);\n");
        workspace.write(
            "mid/mid.c",
            "#include <leaf.h>\n#include \"mid.h\"\nint mid_value(void) { return leaf_value() + 1; }\n",
        );
        workspace.write(
            "mid/package.toml",
            &format!(
                "{}\n[dependencies]\nleaf = {{ path = \"../leaf\" }}\n",
                DEFINITION.replace("NAME", "mid")
            ),
        );

        workspace.write(
            "project/crux.toml",
            "[project]\nname = \"app\"\nversion = \"0.1.0\"\nlanguage = \"c\"\n\n\
             [dependencies]\nmid = { path = \"../mid\" }\n",
        );
        workspace.write(
            "project/src/main.c",
            "#include <stdio.h>\n#include <mid.h>\nint main(void) { printf(\"value=%d\\n\", mid_value()); return 0; }\n",
        );
        workspace
    }

    fn set_leaf_value(&self, value: u32) {
        self.write(
            "leaf/leaf.c",
            &format!("#include \"leaf.h\"\nint leaf_value(void) {{ return {value}; }}\n"),
        );
    }

    fn write(&self, path: &str, content: &str) {
        let path = self.root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn crux(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_crux"))
            .args(args)
            .current_dir(self.root.join("project"))
            .env("CRUX_HOME", self.root.join("home"))
            .env("XDG_CACHE_HOME", self.root.join("cache"))
            .output()
            .unwrap()
    }

    fn succeed(&self, args: &[&str]) -> String {
        let output = self.crux(args);
        assert!(output.status.success(), "{args:?}\n{}", text(&output));
        text(&output)
    }

    /// The fingerprint directories of one package's builds.
    fn builds(&self, package: &str) -> Vec<PathBuf> {
        let dir = self.root.join("project/.crux/builds").join(package);
        fs::read_dir(dir.join("1.0.0"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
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

fn only(paths: Vec<PathBuf>) -> PathBuf {
    assert_eq!(paths.len(), 1, "{paths:?}");
    paths.into_iter().next().unwrap()
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

#[test]
fn meson_packages_build_install_link_and_rebuild_through_crux_run() {
    if !tools_available("meson_packages_build_install_link_and_rebuild") {
        return;
    }
    let workspace = Workspace::new("chain");
    workspace.succeed(&["lock"]);
    let output = workspace.succeed(&["run"]);
    assert!(output.contains("value=8"), "{output}");

    let build_root = only(workspace.builds("leaf"));
    let installed = workspace
        .root
        .join("project/.crux/installed/leaf/1.0.0")
        .join(build_root.file_name().unwrap());
    for file in ["lib/libleaf.a", "include/leaf.h", "lib/pkgconfig/leaf.pc"] {
        assert!(installed.join(file).is_file(), "missing {file}");
    }
    let metadata = read(&build_root.join("metadata.toml"));
    assert!(metadata.contains("build_system = \"meson\""), "{metadata}");
    assert!(
        metadata.contains("build_tool_version = \"meson "),
        "{metadata}"
    );
    assert!(metadata.contains("backend = \"ninja "), "{metadata}");
    // Legacy fields remain for backward compatibility and fingerprint identity.
    assert!(metadata.contains("cmake_version = \"meson "), "{metadata}");
    assert!(metadata.contains("generator = \"ninja "), "{metadata}");
    assert!(!metadata.contains("meson-private"), "{metadata}");
    assert!(build_root.join("logs/install.log").is_file());

    // An unchanged project reuses the build.
    let output = workspace.succeed(&["run"]);
    assert!(output.contains("value=8"), "{output}");
    assert_eq!(workspace.builds("leaf").len(), 1);
    assert_eq!(workspace.builds("mid").len(), 1);

    // Editing the leaf source rebuilds it and its dependent.
    workspace.set_leaf_value(40);
    let output = workspace.succeed(&["run"]);
    assert!(output.contains("value=41"), "{output}");
}

#[test]
fn forced_and_debug_builds_configure_again() {
    if !tools_available("forced_and_debug_builds_configure_again") {
        return;
    }
    let workspace = Workspace::new("force");
    workspace.succeed(&["lock"]);
    workspace.succeed(&["install"]);
    workspace.succeed(&["build", "--force"]);
    workspace.succeed(&["install", "--profile", "debug"]);
    assert_eq!(workspace.builds("leaf").len(), 2);
}

#[test]
fn a_failed_setup_is_reported_and_can_be_fixed() {
    if !tools_available("a_failed_setup_is_reported_and_can_be_fixed") {
        return;
    }
    let workspace = Workspace::new("failure");
    let definition = read(&workspace.root.join("leaf/meson.build"));
    workspace.write(
        "leaf/meson.build",
        &format!("{definition}error('leaf is broken')\n"),
    );
    workspace.succeed(&["lock"]);

    let output = workspace.crux(&["install"]);
    let message = text(&output);
    assert!(!output.status.success(), "{message}");
    assert!(
        message.contains("package configuration failed"),
        "{message}"
    );
    assert!(message.contains("leaf is broken"), "{message}");
    assert!(message.contains("original Meson"), "{message}");

    workspace.write("leaf/meson.build", &definition);
    workspace.succeed(&["lock", "--update"]);
    workspace.succeed(&["install"]);
}

#[test]
fn a_meson_declaration_without_meson_build_does_not_fall_back_to_cmake() {
    let workspace = Workspace::new("marker");
    fs::remove_file(workspace.root.join("leaf/meson.build")).unwrap();
    workspace.write(
        "leaf/CMakeLists.txt",
        "cmake_minimum_required(VERSION 3.16)\nproject(leaf LANGUAGES NONE)\ninstall(FILES leaf.h DESTINATION include)\n",
    );
    workspace.succeed(&["lock"]);

    let output = workspace.crux(&["install"]);
    let message = text(&output);
    assert!(!output.status.success(), "{message}");
    assert!(message.contains("missing meson.build"), "{message}");
}

#[test]
fn a_cpp_meson_package_installs_a_shared_library_and_supplies_pc_flags() {
    if !tools_available("cpp_shared_pc_flags") {
        return;
    }
    let workspace = Workspace::custom(
        "cpp-shared",
        &[
            (
                "shape/meson.build",
                "project('shape', 'cpp', version: '1.0.0')\n\
                 lib = shared_library('shape', 'shape.cpp', install: true)\n\
                 install_headers('shape.h', subdir: 'shape')\n\
                 import('pkgconfig').generate(lib,\n\
                     name: 'shape',\n\
                     description: 'shape',\n\
                     subdirs: ['shape'],\n\
                     extra_cflags: ['-DCRUX_PKGCONFIG_SHAPE=42'],\n\
                 )\n",
            ),
            ("shape/shape.h", "#pragma once\nint shape_value();\n"),
            (
                "shape/shape.cpp",
                "#include \"shape.h\"\nint shape_value() { return 42; }\n",
            ),
            ("shape/package.toml", &DEFINITION.replace("NAME", "shape")),
            (
                "project/crux.toml",
                "[project]\nname = \"app\"\nversion = \"0.1.0\"\nlanguage = \"cpp\"\n\n\
                 [dependencies]\nshape = { path = \"../shape\" }\n",
            ),
            (
                "project/src/main.cpp",
                "#include <cstdio>\n#include <shape.h>\n\
                 #ifndef CRUX_PKGCONFIG_SHAPE\n#error \"pkg-config compile option missing\"\n#endif\n\
                 int main() { std::printf(\"value=%d\\n\", shape_value()); return 0; }\n",
            ),
        ],
    );

    workspace.succeed(&["lock"]);
    let output = workspace.succeed(&["run"]);
    assert!(output.contains("value=42"), "{output}");

    let build_root = only(workspace.builds("shape"));
    let installed = workspace
        .root
        .join("project/.crux/installed/shape/1.0.0")
        .join(build_root.file_name().unwrap());
    assert!(
        installed.join("lib/libshape.so").is_file(),
        "no shared library"
    );
    assert!(installed.join("include/shape/shape.h").is_file());
    let metadata = read(&build_root.join("metadata.toml"));
    assert!(metadata.contains("build_system = \"meson\""), "{metadata}");
}

#[test]
fn a_libdrm_style_pc_file_resolves_the_header_directory_and_flags() {
    if !tools_available("libdrm_style_pc") {
        return;
    }
    // Real libdrm bakes `prefix=/usr/local` into its .pc file and keeps the
    // public headers in `include/drm/`. Both details must come from pkg-config
    // metadata, not from guessing an include directory from the install tree.
    let pc = "prefix=/usr/local\nexec_prefix=${prefix}\nlibdir=${exec_prefix}/lib\n\
              includedir=${prefix}/include\n\n\
              Name: libdrm\nDescription: Userspace interface to kernel DRM services\n\
              Version: 2.4.134\nLibs: -L${libdir} -ldrm\n\
              Cflags: -I${includedir} -I${includedir}/drm -D_FILE_OFFSET_BITS=64\n";
    let workspace = Workspace::custom(
        "libdrm",
        &[
            (
                "libdrm/meson.build",
                "project('libdrm', 'c', version: '2.4.134')\n\
                 lib = library('drm', 'drm.c', install: true)\n\
                 install_headers('drm.h', subdir: 'drm')\n\
                 configure_file(input: 'libdrm.pc.in', output: 'libdrm.pc', copy: true,\n\
                     install: true, install_dir: 'lib/pkgconfig')\n",
            ),
            ("libdrm/libdrm.pc.in", pc),
            ("libdrm/drm.h", "#pragma once\nint drm_probe(void);\n"),
            (
                "libdrm/drm.c",
                "#include \"drm.h\"\nint drm_probe(void) { return 7; }\n",
            ),
            (
                // A distinct Crux name avoids colliding with the catalog-only
                // libdrm entry; the .pc module and header layout are unchanged.
                "libdrm/package.toml",
                "[package]\nname = \"libdrm-pilot\"\nversion = \"2.4.134\"\n\n\
                 [build]\nsystem = \"meson\"\n",
            ),
            (
                "project/crux.toml",
                "[project]\nname = \"app\"\nversion = \"0.1.0\"\nlanguage = \"c\"\n\n\
                 [dependencies]\nlibdrm-pilot = { path = \"../libdrm\" }\n",
            ),
            (
                "project/src/main.c",
                "#include <stdio.h>\n#include <drm.h>\n\
                 #ifndef _FILE_OFFSET_BITS\n#error \"pkg-config compile option missing\"\n#endif\n\
                 int main(void) { printf(\"drm=%d\\n\", drm_probe()); return 0; }\n",
            ),
        ],
    );

    workspace.succeed(&["lock"]);
    let output = workspace.succeed(&["run"]);
    assert!(output.contains("drm=7"), "{output}");
}

#[test]
fn a_meson_package_consumes_a_cmake_dependency_through_pkg_config() {
    if !tools_available("meson_consumes_cmake") {
        return;
    }
    let leaf_pc = "prefix=${pcfiledir}/../..\nincludedir=${prefix}/include\n\
                   libdir=${prefix}/lib\n\n\
                   Name: leaf\nDescription: leaf\nVersion: 1.0.0\n\
                   Cflags: -I${includedir}\nLibs: -L${libdir} -lleaf\n";
    let workspace = Workspace::custom(
        "mixed",
        &[
            (
                "leaf/CMakeLists.txt",
                "cmake_minimum_required(VERSION 3.16)\nproject(leaf C)\n\
                 add_library(leaf STATIC leaf.c)\n\
                 install(TARGETS leaf ARCHIVE DESTINATION lib)\n\
                 install(FILES leaf.h DESTINATION include)\n\
                 install(FILES leaf.pc DESTINATION lib/pkgconfig)\n",
            ),
            ("leaf/leaf.h", "#pragma once\nint leaf_value(void);\n"),
            (
                "leaf/leaf.c",
                "#include \"leaf.h\"\nint leaf_value(void) { return 5; }\n",
            ),
            ("leaf/leaf.pc", leaf_pc),
            (
                "leaf/package.toml",
                "[package]\nname = \"leaf\"\nversion = \"1.0.0\"\n",
            ),
            (
                "mid/meson.build",
                "project('mid', 'c', version: '1.0.0')\n\
                 lib = library('mid', 'mid.c', dependencies: dependency('leaf'), install: true)\n\
                 install_headers('mid.h')\n\
                 import('pkgconfig').generate(lib, name: 'mid', description: 'mid')\n",
            ),
            ("mid/mid.h", "#pragma once\nint mid_value(void);\n"),
            (
                "mid/mid.c",
                "#include <leaf.h>\n#include \"mid.h\"\n\
                 int mid_value(void) { return leaf_value() + 2; }\n",
            ),
            (
                "mid/package.toml",
                &format!(
                    "{}\n[dependencies]\nleaf = {{ path = \"../leaf\" }}\n",
                    DEFINITION.replace("NAME", "mid")
                ),
            ),
            (
                "project/crux.toml",
                "[project]\nname = \"app\"\nversion = \"0.1.0\"\nlanguage = \"c\"\n\n\
                 [dependencies]\nmid = { path = \"../mid\" }\n",
            ),
            (
                "project/src/main.c",
                "#include <stdio.h>\n#include <mid.h>\n\
                 int main(void) { printf(\"value=%d\\n\", mid_value()); return 0; }\n",
            ),
        ],
    );

    workspace.succeed(&["lock"]);
    let output = workspace.succeed(&["run"]);
    assert!(output.contains("value=7"), "{output}");
}

/// A package definition must not be able to change what Crux controls, and the
/// options it may set apply in order and select a different build.
#[test]
fn meson_args_apply_in_order_and_cannot_override_crux_options() {
    if !tools_available("meson_args_order_and_protection") {
        return;
    }
    let workspace = Workspace::new("args");
    workspace.write(
        "leaf/meson_options.txt",
        "option('answer', type: 'string', value: '1')\n",
    );
    workspace.write(
        "leaf/meson.build",
        "project('leaf', 'c', version: '1.0.0')\n\
         lib = library('leaf', 'leaf.c', install: true,\n\
             c_args: '-DANSWER=' + get_option('answer'))\n\
         install_headers('leaf.h')\n\
         import('pkgconfig').generate(lib, name: 'leaf', description: 'leaf')\n",
    );
    workspace.write(
        "leaf/leaf.c",
        "#include \"leaf.h\"\nint leaf_value(void) { return ANSWER; }\n",
    );
    let define = |args: &str| {
        workspace.write(
            "leaf/package.toml",
            &format!(
                "[package]\nname = \"leaf\"\nversion = \"1.0.0\"\nschema_version = 2\n\n\
                 [build]\nsystem = \"meson\"\nmeson_args = [{args}]\n"
            ),
        );
    };

    define("\"-Danswer=10\", \"-Danswer=20\"");
    workspace.succeed(&["lock"]);
    let output = workspace.succeed(&["run"]);
    assert!(output.contains("value=21"), "{output}");

    define("\"-Danswer=20\", \"-Danswer=10\"");
    workspace.succeed(&["lock", "--update"]);
    let output = workspace.succeed(&["run"]);
    assert!(output.contains("value=11"), "{output}");
    assert_eq!(workspace.builds("leaf").len(), 2);

    for argument in ["--default-lib=shared", "-Dincludedir=elsewhere"] {
        define(&format!("\"{argument}\""));
        let output = workspace.crux(&["lock", "--update"]);
        let output = if output.status.success() {
            workspace.crux(&["run"])
        } else {
            output
        };
        let message = text(&output);
        assert!(!output.status.success(), "{argument}\n{message}");
        assert!(message.contains(argument), "{message}");
    }
}

/// Two CMake packages writing `.pc` files the way CMake projects usually do:
/// `configure_file` with the configure-time install prefix baked in. `leaf`
/// requires `base`, names its own paths literally, and `base` uses the absolute
/// `CMAKE_INSTALL_FULL_*` directories and a header subdirectory.
fn cmake_pc_files() -> Vec<(&'static str, String)> {
    let cmake = |name: &str, header_destination: &str| {
        format!(
            "cmake_minimum_required(VERSION 3.16)\nproject({name} C)\n\
             include(GNUInstallDirs)\n\
             add_library({name} STATIC {name}.c)\n\
             configure_file({name}.pc.in {name}.pc @ONLY)\n\
             install(TARGETS {name} ARCHIVE DESTINATION ${{CMAKE_INSTALL_LIBDIR}})\n\
             install(FILES {name}.h DESTINATION {header_destination})\n\
             install(FILES ${{CMAKE_CURRENT_BINARY_DIR}}/{name}.pc\n\
                 DESTINATION ${{CMAKE_INSTALL_LIBDIR}}/pkgconfig)\n"
        )
    };
    vec![
        (
            "base/CMakeLists.txt",
            cmake("base", "${CMAKE_INSTALL_INCLUDEDIR}/base-1"),
        ),
        (
            "base/base.pc.in",
            "prefix=@CMAKE_INSTALL_PREFIX@\n\
             includedir=@CMAKE_INSTALL_FULL_INCLUDEDIR@\n\
             libdir=@CMAKE_INSTALL_FULL_LIBDIR@\n\n\
             Name: base\nDescription: base\nVersion: 1.0.0\n\
             Cflags: -I${includedir}/base-1 -DBASE_FLAG=3\nLibs: -L${libdir} -lbase\n"
                .to_string(),
        ),
        (
            "base/base.h",
            "#pragma once\nint base_value(void);\n".to_string(),
        ),
        (
            "base/base.c",
            "#include \"base.h\"\nint base_value(void) { return 30; }\n".to_string(),
        ),
        (
            "base/package.toml",
            "[package]\nname = \"base\"\nversion = \"1.0.0\"\n".to_string(),
        ),
        ("leaf/CMakeLists.txt", cmake("leaf", "include")),
        (
            "leaf/leaf.pc.in",
            "prefix=@CMAKE_INSTALL_PREFIX@\n\n\
             Name: leaf\nDescription: leaf\nVersion: 1.0.0\nRequires: base\n\
             Cflags: -I@CMAKE_INSTALL_PREFIX@/include\n\
             Libs: -L@CMAKE_INSTALL_PREFIX@/lib -lleaf\n"
                .to_string(),
        ),
        (
            "leaf/leaf.h",
            "#pragma once\nint leaf_value(void);\n".to_string(),
        ),
        (
            "leaf/leaf.c",
            "#include \"leaf.h\"\nint leaf_value(void) { return 5; }\n".to_string(),
        ),
        (
            "leaf/package.toml",
            "[package]\nname = \"leaf\"\nversion = \"1.0.0\"\n\n\
             [dependencies]\nbase = { path = \"../base\" }\n"
                .to_string(),
        ),
        (
            "mid/mid.h",
            "#pragma once\nint mid_value(void);\n".to_string(),
        ),
        (
            "mid/mid.c",
            "#include <base.h>\n#include <leaf.h>\n#include \"mid.h\"\n\
             #ifndef BASE_FLAG\n#error \"transitive compile option missing\"\n#endif\n\
             int mid_value(void) { return base_value() + leaf_value() + BASE_FLAG; }\n"
                .to_string(),
        ),
        (
            "project/crux.toml",
            "[project]\nname = \"app\"\nversion = \"0.1.0\"\nlanguage = \"c\"\n\n\
             [dependencies]\nmid = { path = \"../mid\" }\n"
                .to_string(),
        ),
        (
            "project/src/main.c",
            "#include <stdio.h>\n#include <mid.h>\n\
             int main(void) { printf(\"value=%d\\n\", mid_value()); return 0; }\n"
                .to_string(),
        ),
    ]
}

fn consume_cmake_pc_files(name: &str, mid: &[(&str, &str)]) {
    let workspace = Workspace::empty(name);
    for (path, content) in cmake_pc_files() {
        workspace.write(path, &content);
    }
    for (path, content) in mid {
        workspace.write(path, content);
    }
    workspace.succeed(&["lock"]);
    let output = workspace.succeed(&["run"]);
    assert!(output.contains("value=38"), "{output}");

    // The installed files are left exactly as the package wrote them.
    let installed = only(
        fs::read_dir(workspace.root.join("project/.crux/installed/base/1.0.0"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.is_dir())
            .collect(),
    );
    // `GNUInstallDirs` picks `lib` or `lib64` depending on the host.
    let pc = ["lib", "lib64"]
        .iter()
        .map(|libdir| installed.join(libdir).join("pkgconfig/base.pc"))
        .find(|path| path.is_file())
        .expect("installed base.pc");
    let pc = read(&pc);
    assert!(pc.starts_with("prefix=/usr/local\n"), "{pc}");
}

#[test]
fn a_meson_package_consumes_generated_cmake_pc_files() {
    if !tools_available("meson_consumes_generated_cmake_pc") {
        return;
    }
    consume_cmake_pc_files(
        "generated pc meson",
        &[
            (
                "mid/meson.build",
                "project('mid', 'c', version: '1.0.0')\n\
                 lib = library('mid', 'mid.c', dependencies: dependency('leaf'), install: true)\n\
                 install_headers('mid.h')\n\
                 import('pkgconfig').generate(lib, name: 'mid', description: 'mid')\n",
            ),
            (
                "mid/package.toml",
                &format!(
                    "{}\n[dependencies]\nleaf = {{ path = \"../leaf\" }}\n",
                    DEFINITION.replace("NAME", "mid")
                ),
            ),
        ],
    );
}

/// CMake's FindPkgConfig searches `CMAKE_PREFIX_PATH` before `PKG_CONFIG_PATH`.
#[test]
fn a_cmake_package_consumes_generated_cmake_pc_files() {
    consume_cmake_pc_files(
        "generated pc cmake",
        &[
            (
                "mid/CMakeLists.txt",
                "cmake_minimum_required(VERSION 3.16)\nproject(mid C)\n\
                 find_package(PkgConfig REQUIRED)\n\
                 pkg_check_modules(LEAF REQUIRED IMPORTED_TARGET leaf)\n\
                 add_library(mid STATIC mid.c)\n\
                 target_link_libraries(mid PRIVATE PkgConfig::LEAF)\n\
                 install(TARGETS mid ARCHIVE DESTINATION lib)\n\
                 install(FILES mid.h DESTINATION include)\n",
            ),
            (
                "mid/package.toml",
                "[package]\nname = \"mid\"\nversion = \"1.0.0\"\n\n\
                 [dependencies]\nleaf = { path = \"../leaf\" }\n",
            ),
        ],
    );
}

/// `app -> {aaa, bbb} -> zed`, all static. `aaa` and `bbb` use different
/// objects of `zed`, so `zed` must come after both on the link line.
fn link_diamond(name: &str, meson: bool) {
    let workspace = Workspace::empty(name);
    let package = |name: &str, sources: &str, dependencies: &[&str]| {
        let mut definition = if meson {
            DEFINITION.replace("NAME", name)
        } else {
            format!("[package]\nname = \"{name}\"\nversion = \"1.0.0\"\n")
        };
        if !dependencies.is_empty() {
            definition.push_str("\n[dependencies]\n");
            for dependency in dependencies {
                definition.push_str(&format!(
                    "{dependency} = {{ path = \"../{dependency}\" }}\n"
                ));
            }
        }
        workspace.write(&format!("{name}/package.toml"), &definition);
        if meson {
            let sources: Vec<String> = sources
                .split_whitespace()
                .map(|s| format!("'{s}'"))
                .collect();
            let used: String = dependencies
                .iter()
                .map(|d| format!("dependency('{d}'), "))
                .collect();
            workspace.write(
                &format!("{name}/meson.build"),
                &format!(
                    "project('{name}', 'c', version: '1.0.0')\n\
                     lib = library('{name}', {}, dependencies: [{used}], install: true)\n\
                     install_headers('{name}.h')\n\
                     import('pkgconfig').generate(lib, name: '{name}', description: '{name}')\n",
                    sources.join(", ")
                ),
            );
        } else {
            // A package needs its dependencies only to compile its headers
            // against; the application links them all.
            workspace.write(
                &format!("{name}/CMakeLists.txt"),
                &format!(
                    "cmake_minimum_required(VERSION 3.16)\nproject({name} C)\n\
                     add_library({name} STATIC {sources})\n\
                     string(REPLACE \":\" \";\" prefixes \"$ENV{{CMAKE_PREFIX_PATH}}\")\n\
                     foreach(prefix IN LISTS prefixes)\n\
                     target_include_directories({name} PRIVATE ${{prefix}}/include)\n\
                     endforeach()\n\
                     install(TARGETS {name} ARCHIVE DESTINATION lib)\n\
                     install(FILES {name}.h DESTINATION include)\n"
                ),
            );
        }
    };

    package("zed", "z1.c z2.c", &[]);
    workspace.write("zed/zed.h", "int z1(void);\nint z2(void);\n");
    workspace.write("zed/z1.c", "int z1(void) { return 1; }\n");
    workspace.write("zed/z2.c", "int z2(void) { return 20; }\n");
    for (name, call) in [("aaa", "z1"), ("bbb", "z2")] {
        package(name, &format!("{name}.c"), &["zed"]);
        workspace.write(&format!("{name}/{name}.h"), &format!("int {name}(void);\n"));
        workspace.write(
            &format!("{name}/{name}.c"),
            &format!(
                "#include <zed.h>\n#include \"{name}.h\"\nint {name}(void) {{ return {call}(); }}\n"
            ),
        );
    }
    workspace.write(
        "project/crux.toml",
        "[project]\nname = \"app\"\nversion = \"0.1.0\"\nlanguage = \"c\"\n\n\
         [dependencies]\naaa = { path = \"../aaa\" }\nbbb = { path = \"../bbb\" }\n",
    );
    workspace.write(
        "project/src/main.c",
        "#include <stdio.h>\n#include <aaa.h>\n#include <bbb.h>\n\
         int main(void) { printf(\"value=%d\\n\", aaa() + bbb()); return 0; }\n",
    );

    workspace.succeed(&["lock"]);
    let output = workspace.succeed(&["run"]);
    assert!(output.contains("value=21"), "{output}");

    // `zed` is linked once the dependents are, and the order is stable.
    let generated = read(
        &workspace
            .root
            .join("project/.crux/build/generated/CMakeLists.txt"),
    );
    let at = |library: &str| {
        let file = format!("/lib{library}.a\"");
        assert_eq!(generated.matches(&file).count(), 1, "{generated}");
        generated.find(&file).unwrap()
    };
    assert!(at("aaa") < at("bbb"), "{generated}");
    assert!(at("bbb") < at("zed"), "{generated}");
}

#[test]
fn a_diamond_of_cmake_packages_links() {
    link_diamond("diamond-cmake", false);
}

#[test]
fn a_diamond_of_meson_packages_links() {
    if !tools_available("diamond_meson") {
        return;
    }
    link_diamond("diamond-meson", true);
}
