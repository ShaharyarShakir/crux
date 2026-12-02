//! Package integration using pkg-config metadata.
//!
//! Discovers `.pc` files in installed package directories, makes them available
//! via `PKG_CONFIG_PATH`, and queries pkg-config (with an offline fallback parser)
//! to obtain exact header search paths, compiler flags, library search directories,
//! and linker flags.

use crate::install::InstalledFile;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// A structured issue found only by the pure-Rust `.pc` fallback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PkgConfigWarning {
    /// A `Requires` or `Requires.private` module has no `.pc` file available
    /// to the fallback parser, so its flags could not be included.
    UnresolvedRequirement {
        requirement_field: &'static str,
        module: String,
    },
}

impl fmt::Display for PkgConfigWarning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnresolvedRequirement {
                requirement_field,
                module,
            } => write!(
                f,
                "{requirement_field} lists '{module}', but the pure-Rust .pc fallback could not find its metadata"
            ),
        }
    }
}

/// Metadata extracted from pkg-config for an installed package dependency.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PkgConfigMetadata {
    /// Exact include roots specified by `-I` flags.
    pub include_dirs: Vec<PathBuf>,
    /// Exact library search directories specified by `-L` flags.
    pub link_directories: Vec<PathBuf>,
    /// Libraries to link specified by `-l`.
    pub link_libraries: Vec<String>,
    /// Compiler flags not covered by `-I` (e.g. `-D...`, `-pthread`).
    pub compile_options: Vec<String>,
    /// Linker options not covered by `-L` or `-l` (e.g. `-pthread`, `-Wl,...`).
    pub link_options: Vec<String>,
    /// Issues that the pure-Rust fallback could not resolve.
    #[doc(hidden)]
    pub warnings: Vec<PkgConfigWarning>,
}

/// Discovers directories containing `.pc` files within an installed package's files.
pub fn discover_pkg_config_dirs(install_dir: &Path, files: &[InstalledFile]) -> BTreeSet<PathBuf> {
    let mut dirs = BTreeSet::new();
    for file in files {
        let rel = &file.relative_path;
        if let Some(ext) = rel.extension()
            && ext == "pc"
            && let Some(parent) = rel.parent()
        {
            dirs.insert(install_dir.join(parent));
        }
    }
    dirs
}

/// Builds a `PKG_CONFIG_PATH` environment value containing the Crux directories,
/// followed by any ambient `PKG_CONFIG_PATH` so system packages continue working.
pub fn build_pkg_config_path(crux_dirs: &[PathBuf]) -> Option<OsString> {
    join_pkg_config_paths(crux_dirs, std::env::var_os("PKG_CONFIG_PATH").as_deref())
}

fn join_pkg_config_paths(crux_dirs: &[PathBuf], ambient: Option<&OsStr>) -> Option<OsString> {
    if crux_dirs.is_empty() {
        return ambient.map(OsStr::to_os_string);
    }
    let mut all = crux_dirs.to_vec();
    if let Some(existing) = ambient {
        all.extend(std::env::split_paths(existing).filter(|p| !p.as_os_str().is_empty()));
    }
    std::env::join_paths(all).ok()
}

/// Finds all `.pc` files installed by a package: returns pairs of `(module_name, relative_path)`.
pub fn find_package_pc_files(files: &[InstalledFile]) -> Vec<(String, PathBuf)> {
    let mut pc_files = Vec::new();
    for file in files {
        let rel = &file.relative_path;
        if let Some(ext) = rel.extension()
            && ext == "pc"
            && let Some(stem) = rel.file_stem().and_then(|s| s.to_str())
        {
            pc_files.push((stem.to_string(), rel.clone()));
        }
    }
    pc_files.sort();
    pc_files
}

/// Selects the primary `.pc` module name that corresponds to `package_name`.
pub fn select_pc_module_name(
    package_name: &str,
    pc_files: &[(String, PathBuf)],
) -> Option<(String, PathBuf)> {
    if pc_files.is_empty() {
        return None;
    }
    // 1. Exact match (e.g. libdrm -> libdrm.pc, leaf -> leaf.pc)
    if let Some(matched) = pc_files
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(package_name))
    {
        return Some(matched.clone());
    }
    // 2. If package_name starts with "lib", match without "lib" (e.g. libfoo -> foo.pc)
    if let Some(stripped) = package_name.strip_prefix("lib")
        && let Some(matched) = pc_files
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(stripped))
    {
        return Some(matched.clone());
    }
    // 3. If package_name doesn't start with "lib", match with "lib" (e.g. foo -> libfoo.pc)
    let with_lib = format!("lib{package_name}");
    if let Some(matched) = pc_files
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(&with_lib))
    {
        return Some(matched.clone());
    }
    // 4. If exactly one .pc file, select it
    if pc_files.len() == 1 {
        return Some(pc_files[0].clone());
    }
    None
}

/// What pkg-config may see besides the directories it is given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PkgConfigScope {
    /// The environment and this machine's default directories.
    Host,
    /// A target build: nothing from the environment, and with `isolated`, none
    /// of this machine's packages.
    Target { isolated: bool },
}

impl PkgConfigScope {
    fn apply(self, command: &mut Command) {
        if let Self::Target { isolated } = self {
            for key in [
                "PKG_CONFIG_PATH",
                "PKG_CONFIG_LIBDIR",
                "PKG_CONFIG_SYSROOT_DIR",
            ] {
                command.env_remove(key);
            }
            if isolated {
                command.env("PKG_CONFIG_LIBDIR", "");
            }
        }
    }
}

/// Queries pkg-config metadata for a package module, using the real `pkg-config` tool
/// when available, and falling back to a pure-Rust `.pc` file parser.
pub fn query_pkg_config_metadata(
    module_name: &str,
    pkg_config_path: Option<&OsStr>,
    install_dir: &Path,
    pc_file_rel: Option<&Path>,
    scope: PkgConfigScope,
) -> Option<PkgConfigMetadata> {
    // 1. Try invoking the real pkg-config executable
    if let Some(meta) =
        query_pkg_config_executable(module_name, pkg_config_path, install_dir, scope)
    {
        return Some(meta);
    }
    // 2. Fallback: parse the .pc file directly
    if let Some(rel) = pc_file_rel {
        let full_path = install_dir.join(rel);
        if let Ok(content) = fs::read_to_string(&full_path) {
            return Some(parse_pc_file_fallback_with_path(
                &content,
                &full_path,
                install_dir,
                pkg_config_path,
            ));
        }
    }
    None
}

fn query_pkg_config_executable(
    module_name: &str,
    pkg_config_path: Option<&OsStr>,
    install_dir: &Path,
    scope: PkgConfigScope,
) -> Option<PkgConfigMetadata> {
    let mut cflags_cmd = Command::new("pkg-config");
    scope.apply(&mut cflags_cmd);
    // A Crux dependency is relocated, so prefix must be derived from where its
    // .pc file actually lives instead of the configure-time prefix baked into it.
    cflags_cmd
        .arg("--define-prefix")
        .arg("--cflags")
        .arg(module_name);
    if let Some(path) = pkg_config_path {
        cflags_cmd.env("PKG_CONFIG_PATH", path);
    }
    let cflags_out = cflags_cmd.output().ok()?;
    if !cflags_out.status.success() {
        return None;
    }

    let mut libs_cmd = Command::new("pkg-config");
    scope.apply(&mut libs_cmd);
    libs_cmd
        .arg("--define-prefix")
        .arg("--libs")
        .arg(module_name);
    if let Some(path) = pkg_config_path {
        libs_cmd.env("PKG_CONFIG_PATH", path);
    }
    let libs_out = libs_cmd.output().ok()?;
    if !libs_out.status.success() {
        return None;
    }

    let cflags_str = String::from_utf8_lossy(&cflags_out.stdout);
    let libs_str = String::from_utf8_lossy(&libs_out.stdout);

    let mut meta = PkgConfigMetadata::default();
    parse_cflags_str(&cflags_str, install_dir, &mut meta);
    parse_libs_str(&libs_str, install_dir, &mut meta);
    Some(meta)
}

fn split_shell_words(s: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;

    for ch in s.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            continue;
        }
        if ch == '\\' && !in_single {
            escaped = true;
            continue;
        }
        if ch == '\'' && !in_double {
            in_single = !in_single;
            continue;
        }
        if ch == '"' && !in_single {
            in_double = !in_double;
            continue;
        }
        if ch.is_whitespace() && !in_single && !in_double {
            if !current.is_empty() {
                words.push(current);
                current = String::new();
            }
            continue;
        }
        current.push(ch);
    }
    if !current.is_empty() {
        words.push(current);
    }
    words
}

fn parse_cflags_str(cflags: &str, install_dir: &Path, meta: &mut PkgConfigMetadata) {
    for word in split_shell_words(cflags) {
        if let Some(path_str) = word.strip_prefix("-I") {
            let path = PathBuf::from(path_str);
            let resolved = if path.is_relative() {
                crate::core::paths::normalize_path(&install_dir.join(path))
            } else {
                crate::core::paths::normalize_path(&path)
            };
            if !meta.include_dirs.contains(&resolved) {
                meta.include_dirs.push(resolved);
            }
        } else if !word.is_empty() && !meta.compile_options.contains(&word) {
            meta.compile_options.push(word);
        }
    }
}

fn parse_libs_str(libs: &str, install_dir: &Path, meta: &mut PkgConfigMetadata) {
    for word in split_shell_words(libs) {
        if let Some(path_str) = word.strip_prefix("-L") {
            let path = PathBuf::from(path_str);
            let resolved = if path.is_relative() {
                crate::core::paths::normalize_path(&install_dir.join(path))
            } else {
                crate::core::paths::normalize_path(&path)
            };
            if !meta.link_directories.contains(&resolved) {
                meta.link_directories.push(resolved);
            }
        } else if let Some(lib_name) = word.strip_prefix("-l") {
            if !lib_name.is_empty() && !meta.link_libraries.iter().any(|l| l == lib_name) {
                meta.link_libraries.push(lib_name.to_string());
            }
        } else if !word.is_empty() && !meta.link_options.contains(&word) {
            meta.link_options.push(word);
        }
    }
}

/// Pure-Rust fallback parser for `.pc` files when `pkg-config` is not in PATH.
fn parse_pc_file_fallback_with_path(
    content: &str,
    pc_file_path: &Path,
    install_dir: &Path,
    pkg_config_path: Option<&OsStr>,
) -> PkgConfigMetadata {
    let mut variables: BTreeMap<String, String> = BTreeMap::new();
    let pcfiledir = pc_file_path
        .parent()
        .unwrap_or(install_dir)
        .to_string_lossy()
        .to_string();
    variables.insert("pcfiledir".to_string(), pcfiledir);

    let mut cflags_raw = String::new();
    let mut libs_raw = String::new();
    let mut requirements: Vec<(&'static str, String)> = Vec::new();

    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }

        // Keyword fields come first: their values may contain '=' (for
        // example `-DFOO=1`), which must not be read as a variable assignment.
        if let Some((key, val)) = trimmed.split_once(':') {
            let key = key.trim().to_ascii_lowercase();
            if key == "cflags" {
                cflags_raw = val.trim().to_string();
                continue;
            }
            if key == "libs" {
                libs_raw = val.trim().to_string();
                continue;
            }
            if key == "requires" || key == "requires.private" {
                let field = if key == "requires" {
                    "Requires"
                } else {
                    "Requires.private"
                };
                for module in requirement_modules(val) {
                    requirements.push((field, module));
                }
                continue;
            }
        }

        // Variable assignment: key=value
        if let Some((key, val)) = trimmed.split_once('=') {
            let key = key.trim();
            let val = val.trim();
            let expanded = expand_variables(val, &variables);
            // A Crux-installed package may still bake a system prefix into its
            // .pc file. Rebind it to the directory Crux actually installed into.
            let final_val = if key == "prefix" && matches!(expanded.as_str(), "/usr" | "/usr/local")
            {
                install_dir.to_string_lossy().to_string()
            } else {
                expanded
            };
            variables.insert(key.to_string(), final_val);
        }
    }

    // Expand only after every variable is known: pkg-config resolves fields
    // lazily, and variables need not precede the field that uses them.
    let mut meta = PkgConfigMetadata::default();
    parse_cflags_str(
        &expand_variables(&cflags_raw, &variables),
        install_dir,
        &mut meta,
    );
    parse_libs_str(
        &expand_variables(&libs_raw, &variables),
        install_dir,
        &mut meta,
    );

    let search_dirs = fallback_search_dirs(pc_file_path, install_dir, pkg_config_path);
    let mut seen = BTreeSet::new();
    for (field, module) in requirements {
        if !seen.insert((field, module.clone())) {
            continue;
        }
        let file_name = format!("{module}.pc");
        if !search_dirs.iter().any(|dir| dir.join(&file_name).is_file()) {
            meta.warnings.push(PkgConfigWarning::UnresolvedRequirement {
                requirement_field: field,
                module,
            });
        }
    }
    meta
}

fn requirement_modules(value: &str) -> Vec<String> {
    let mut words = value.split_whitespace();
    let mut modules = Vec::new();
    while let Some(word) = words.next() {
        if word.starts_with('<') || word.starts_with('>') || word.starts_with('=') {
            // The following token is the version in `module >= 1.2`.
            let _ = words.next();
        } else {
            modules.push(word.to_string());
        }
    }
    modules
}

fn fallback_search_dirs(
    pc_file_path: &Path,
    install_dir: &Path,
    pkg_config_path: Option<&OsStr>,
) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(parent) = pc_file_path.parent() {
        dirs.push(parent.to_path_buf());
    }
    dirs.push(install_dir.to_path_buf());
    if let Some(path) = pkg_config_path {
        dirs.extend(std::env::split_paths(path));
    }
    dirs
}

fn expand_variables(input: &str, vars: &BTreeMap<String, String>) -> String {
    let mut result = input.to_string();
    for _ in 0..10 {
        let mut changed = false;
        for (k, v) in vars {
            let pattern = format!("${{{k}}}");
            if result.contains(&pattern) {
                result = result.replace(&pattern, v);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::install::InstalledFileType;

    #[test]
    fn test_discover_pkg_config_dirs() {
        let install_dir = Path::new("/install/prefix");
        let files = [
            InstalledFile {
                relative_path: PathBuf::from("include/drm/drm.h"),
                file_type: InstalledFileType::Header,
                size_bytes: 10,
            },
            InstalledFile {
                relative_path: PathBuf::from("lib/pkgconfig/libdrm.pc"),
                file_type: InstalledFileType::Other,
                size_bytes: 200,
            },
            InstalledFile {
                relative_path: PathBuf::from("share/pkgconfig/other.pc"),
                file_type: InstalledFileType::Other,
                size_bytes: 150,
            },
        ];
        let dirs = discover_pkg_config_dirs(install_dir, &files);
        assert_eq!(dirs.len(), 2);
        assert!(dirs.contains(&PathBuf::from("/install/prefix/lib/pkgconfig")));
        assert!(dirs.contains(&PathBuf::from("/install/prefix/share/pkgconfig")));
    }

    #[test]
    fn test_join_pkg_config_paths_keeps_crux_entries_first() {
        let crux = [PathBuf::from("/crux/a"), PathBuf::from("/crux/b")];
        let ambient =
            std::env::join_paths([PathBuf::from("/system"), PathBuf::from("/other")]).unwrap();
        let joined = join_pkg_config_paths(&crux, Some(&ambient)).unwrap();
        let parts: Vec<PathBuf> = std::env::split_paths(&joined).collect();
        assert_eq!(
            parts,
            vec![
                PathBuf::from("/crux/a"),
                PathBuf::from("/crux/b"),
                PathBuf::from("/system"),
                PathBuf::from("/other"),
            ]
        );
        assert_eq!(
            join_pkg_config_paths(&[], Some(OsStr::new("/system"))).unwrap(),
            OsString::from("/system")
        );
        assert_eq!(join_pkg_config_paths(&[], None), None);
    }

    #[test]
    fn test_select_pc_module_name() {
        let pc_files = [
            (
                "libdrm_amdgpu".to_string(),
                PathBuf::from("lib/pkgconfig/libdrm_amdgpu.pc"),
            ),
            (
                "libdrm".to_string(),
                PathBuf::from("lib/pkgconfig/libdrm.pc"),
            ),
            (
                "libdrm_radeon".to_string(),
                PathBuf::from("lib/pkgconfig/libdrm_radeon.pc"),
            ),
        ];
        let selected = select_pc_module_name("libdrm", &pc_files);
        assert_eq!(
            selected,
            Some((
                "libdrm".to_string(),
                PathBuf::from("lib/pkgconfig/libdrm.pc")
            ))
        );

        // stripped "lib" match
        let selected2 = select_pc_module_name("drm", &pc_files);
        assert_eq!(
            selected2,
            Some((
                "libdrm".to_string(),
                PathBuf::from("lib/pkgconfig/libdrm.pc")
            ))
        );
    }

    #[test]
    fn test_parse_pc_file_fallback() {
        let pc_content = r#"
prefix=${pcfiledir}/../..
includedir=${prefix}/include
libdir=${prefix}/lib

Name: libdrm
Description: Userspace interface to kernel DRM services
Version: 2.4.134
Libs: -L${libdir} -ldrm -pthread
Cflags: -I${includedir} -I${includedir}/libdrm -D_FILE_OFFSET_BITS=64
"#;
        let install_dir = Path::new("/test/install/libdrm");
        let pc_path = install_dir.join("lib/pkgconfig/libdrm.pc");
        let meta = parse_pc_file_fallback_with_path(pc_content, &pc_path, install_dir, None);

        assert_eq!(
            meta.include_dirs,
            vec![
                PathBuf::from("/test/install/libdrm/include"),
                PathBuf::from("/test/install/libdrm/include/libdrm"),
            ]
        );
        assert_eq!(
            meta.link_directories,
            vec![PathBuf::from("/test/install/libdrm/lib")]
        );
        assert_eq!(meta.link_libraries, vec!["drm"]);
        assert_eq!(meta.compile_options, vec!["-D_FILE_OFFSET_BITS=64"]);
        assert_eq!(meta.link_options, vec!["-pthread"]);
    }

    #[test]
    fn fallback_reports_unresolved_transitive_requirements() {
        let pc_content = r#"
Name: leaf
Version: 1.0
Requires: missing-one >= 1.2 other-one
Requires.private: private-one
Cflags: -I${includedir} -DLEAF=1
Libs: -L${libdir} -lleaf
"#;
        let install_dir = Path::new("/test/install/leaf");
        let pc_path = install_dir.join("lib/pkgconfig/leaf.pc");
        let meta = parse_pc_file_fallback_with_path(pc_content, &pc_path, install_dir, None);

        assert_eq!(meta.link_libraries, vec!["leaf"]);
        assert_eq!(meta.compile_options, vec!["-DLEAF=1"]);
        assert_eq!(
            meta.warnings,
            vec![
                PkgConfigWarning::UnresolvedRequirement {
                    requirement_field: "Requires",
                    module: "missing-one".to_string(),
                },
                PkgConfigWarning::UnresolvedRequirement {
                    requirement_field: "Requires",
                    module: "other-one".to_string(),
                },
                PkgConfigWarning::UnresolvedRequirement {
                    requirement_field: "Requires.private",
                    module: "private-one".to_string(),
                },
            ]
        );
    }

    #[test]
    fn test_field_values_with_equals_and_late_variables() {
        // A `-DNAME=value` flag must not be read as a variable assignment,
        // and fields may use variables declared later in the file.
        let pc_content = r#"
includedir=${prefix}/include

Name: sample
Version: 1.0
Cflags: -I${includedir} -DSAMPLE_MODE=fast
Libs: -L${libdir} -lsample
prefix=/test/install/nested
libdir=${prefix}/lib
"#;
        let install_dir = Path::new("/test/install/nested");
        let pc_path = install_dir.join("lib/pkgconfig/sample.pc");
        let meta = parse_pc_file_fallback_with_path(pc_content, &pc_path, install_dir, None);

        assert_eq!(
            meta.include_dirs,
            vec![PathBuf::from("/test/install/nested/include")]
        );
        assert_eq!(meta.compile_options, vec!["-DSAMPLE_MODE=fast"]);
        assert_eq!(
            meta.link_directories,
            vec![PathBuf::from("/test/install/nested/lib")]
        );
        assert_eq!(meta.link_libraries, vec!["sample"]);
    }
}
