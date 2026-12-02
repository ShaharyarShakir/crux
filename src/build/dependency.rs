//! Dependency linking model for application builds.
//!
//! Application builds link against packages that Crux previously resolved,
//! acquired, built, and installed under `.crux/installed/`. This module turns
//! the validated on-disk installation inventory into a deterministic set of
//! include directories, link directories, and library files that the generated
//! internal CMake project can consume directly.
//!
//! Design constraints:
//!
//! * Only validated installations are used; an incomplete or corrupt install
//!   produces an actionable error instead of silently linking stale files.
//! * Transitive dependencies are included and ordered so that dependents come
//!   before the libraries they depend on (required by single-pass linkers).
//! * Static libraries are preferred when a package installs both static and
//!   shared variants, matching source-first, self-contained link semantics.
//! * Shared library directories are exposed as runtime directories so the
//!   generated build tree records a usable RPATH.

use super::BuildError;
use super::pkg_config::PkgConfigScope;
use crate::dependency::Dependency;
use crate::install::{InstalledFile, InstalledFileType};
use crate::integrate::validation::{ValidatedPackageInstallation, validate_installation_in};
use crate::package::PackageName;
use crate::resolution::lockfile::Lockfile;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// A single dependency linked into an application build.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct AppDependency {
    /// Package name.
    pub name: String,
    /// Resolved package version.
    pub version: semver::Version,
    /// Validated installation fingerprint (directory name).
    pub fingerprint: String,
    /// Absolute installation directory.
    pub install_dir: PathBuf,
    /// Deterministically ordered include roots.
    pub include_dirs: Vec<PathBuf>,
    /// Deterministically ordered library search directories.
    pub link_directories: Vec<PathBuf>,
    /// Absolute library files to place on the link line.
    pub link_libraries: Vec<PathBuf>,
    /// Directories containing shared libraries needed at runtime.
    pub runtime_directories: Vec<PathBuf>,
    /// Compiler flags (e.g. from pkg-config) attached to the application target.
    pub compile_options: Vec<String>,
    /// Linker flags (e.g. from pkg-config) attached to the application target.
    pub link_options: Vec<String>,
}

/// The complete, deterministically ordered dependency link plan.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppDependencyPlan {
    /// Dependencies ordered dependents-before-dependencies.
    pub dependencies: Vec<AppDependency>,
}

impl AppDependencyPlan {
    /// Returns true when the application declares no dependencies.
    pub fn is_empty(&self) -> bool {
        self.dependencies.is_empty()
    }

    /// Returns the number of linked dependencies (including transitives).
    pub fn len(&self) -> usize {
        self.dependencies.len()
    }

    /// Collects all include directories in link order, de-duplicated.
    pub fn include_dirs(&self) -> Vec<PathBuf> {
        dedup_in_order(self.dependencies.iter().flat_map(|d| d.include_dirs.iter()))
    }

    /// Collects all link directories in link order, de-duplicated.
    pub fn link_directories(&self) -> Vec<PathBuf> {
        dedup_in_order(
            self.dependencies
                .iter()
                .flat_map(|d| d.link_directories.iter()),
        )
    }

    /// Collects all library files in link order (duplicates preserved).
    pub fn link_libraries(&self) -> Vec<PathBuf> {
        self.dependencies
            .iter()
            .flat_map(|d| d.link_libraries.iter().cloned())
            .collect()
    }

    /// Collects all runtime shared-library directories, de-duplicated.
    pub fn runtime_directories(&self) -> Vec<PathBuf> {
        dedup_in_order(
            self.dependencies
                .iter()
                .flat_map(|d| d.runtime_directories.iter()),
        )
    }

    /// Collects all compiler options in link order, de-duplicated.
    pub fn compile_options(&self) -> Vec<String> {
        dedup_strings_in_order(
            self.dependencies
                .iter()
                .flat_map(|d| d.compile_options.iter()),
        )
    }

    /// Collects all linker options in link order, de-duplicated.
    pub fn link_options(&self) -> Vec<String> {
        dedup_strings_in_order(self.dependencies.iter().flat_map(|d| d.link_options.iter()))
    }
}

fn dedup_strings_in_order<'a>(items: impl Iterator<Item = &'a String>) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for item in items {
        if seen.insert(item.clone()) {
            out.push(item.clone());
        }
    }
    out
}

fn dedup_in_order<'a>(items: impl Iterator<Item = &'a PathBuf>) -> Vec<PathBuf> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for item in items {
        if seen.insert(item.clone()) {
            out.push(item.clone());
        }
    }
    out
}

/// Builds the dependency link plan for an application.
///
/// `direct` are the application's declared direct dependencies. The lockfile
/// must contain every direct dependency and every transitive dependency.
pub fn plan_app_dependencies(
    project_root: &Path,
    lockfile: &Lockfile,
    direct: &[Dependency],
    profile: super::metadata::BuildProfile,
) -> Result<AppDependencyPlan, BuildError> {
    plan_dependencies_in(
        &project_root.join(".crux"),
        lockfile,
        direct,
        profile,
        PkgConfigScope::Host,
    )
}

/// [`plan_app_dependencies`] against a project's state directory.
pub(crate) fn plan_dependencies_in(
    state_dir: &Path,
    lockfile: &Lockfile,
    direct: &[Dependency],
    profile: super::metadata::BuildProfile,
    scope: PkgConfigScope,
) -> Result<AppDependencyPlan, BuildError> {
    if direct.is_empty() {
        return Ok(AppDependencyPlan::default());
    }

    let mut locked_by_name = BTreeMap::new();
    for pkg in &lockfile.packages {
        locked_by_name.insert(pkg.name.as_str(), pkg);
    }

    let ordered_names = link_order(direct.iter().map(|dep| dep.name().as_str()), |name| {
        let locked = locked_by_name.get(name)?;
        Some(
            locked
                .dependencies
                .iter()
                .map(|d| d.name().as_str())
                .collect(),
        )
    })
    .map_err(|name| {
        let requirement = direct
            .iter()
            .find(|d| d.name().as_str() == name)
            .map(|d| d.version_req().to_string())
            .unwrap_or_else(|| "*".to_string());
        BuildError::MissingDependency {
            name,
            version: requirement,
            profile: profile.to_string(),
            reason: "the dependency is declared in crux.toml but missing from crux.lock; \
                     run 'crux lock' to update the lockfile"
                .to_string(),
        }
    })?;

    let mut validated_packages = Vec::with_capacity(ordered_names.len());
    for name in &ordered_names {
        let locked = locked_by_name
            .get(name.as_str())
            .expect("locked package presence validated above");

        let validated = validate_installation_in(
            state_dir,
            locked.name.as_str(),
            &locked.version.to_string(),
            profile,
        )
        .map_err(|err| BuildError::MissingDependency {
            name: locked.name.as_str().to_string(),
            version: locked.version.to_string(),
            profile: profile.to_string(),
            reason: format!(
                "{err}\n  run 'crux install --profile {}' to install it",
                profile.as_str()
            ),
        })?;

        validated_packages.push(validated);
    }

    // Discover all pkg-config directories across dependencies and construct PKG_CONFIG_PATH
    let mut all_pkg_config_dirs = BTreeSet::new();
    for pkg in &validated_packages {
        all_pkg_config_dirs.extend(crate::build::pkg_config::discover_pkg_config_dirs(
            &pkg.install_dir,
            &pkg.metadata.installed_files,
        ));
    }
    let pkg_config_dirs_vec: Vec<PathBuf> = all_pkg_config_dirs.into_iter().collect();
    let pkg_config_path = match scope {
        PkgConfigScope::Host => {
            crate::build::pkg_config::build_pkg_config_path(&pkg_config_dirs_vec)
        }
        PkgConfigScope::Target { .. } => std::env::join_paths(&pkg_config_dirs_vec).ok(),
    };

    let mut dependencies = Vec::with_capacity(validated_packages.len());
    for validated in validated_packages {
        dependencies.push(build_link_entry(
            validated,
            pkg_config_path.as_deref(),
            scope,
        )?);
    }

    Ok(AppDependencyPlan { dependencies })
}

/// Orders `direct` and everything they depend on so that each package comes
/// before all of its dependencies, as single-pass linkers require. This is the
/// reverse postorder of a depth-first walk. The walk takes the last package
/// first, so unrelated packages keep their declared order once reversed.
/// `dependencies_of` returns `None` for an unknown package, whose name is then
/// the error.
fn link_order<'a>(
    direct: impl Iterator<Item = &'a str>,
    dependencies_of: impl Fn(&'a str) -> Option<Vec<&'a str>>,
) -> Result<Vec<String>, String> {
    let mut order = Vec::new();
    let mut visited = BTreeSet::new();
    // `true` marks a package whose dependencies have all been emitted.
    let mut stack: Vec<(&str, bool)> = direct.map(|name| (name, false)).collect();
    while let Some((name, done)) = stack.pop() {
        if done {
            order.push(name.to_string());
        } else if visited.insert(name) {
            let dependencies = dependencies_of(name).ok_or_else(|| name.to_string())?;
            stack.push((name, true));
            stack.extend(dependencies.into_iter().map(|d| (d, false)));
        }
    }
    order.reverse();
    Ok(order)
}

fn build_link_entry(
    validated: ValidatedPackageInstallation,
    pkg_config_path: Option<&std::ffi::OsStr>,
    scope: PkgConfigScope,
) -> Result<AppDependency, BuildError> {
    let install_dir = validated.install_dir.clone();
    let files = &validated.metadata.installed_files;
    let package_name = validated.package_id.name();

    let mut include_dirs = derive_include_dirs(&install_dir, files);
    let (mut link_libraries, runtime_directories) = derive_link_libraries(&install_dir, files);

    let mut link_directories = BTreeSet::new();
    for lib in &link_libraries {
        if let Some(parent) = lib.parent() {
            link_directories.insert(parent.to_path_buf());
        }
    }

    let mut compile_options = Vec::new();
    let mut link_options = Vec::new();

    // Query pkg-config metadata if .pc files are present
    let pc_files = crate::build::pkg_config::find_package_pc_files(files);
    if let Some((module_name, pc_rel_path)) =
        crate::build::pkg_config::select_pc_module_name(package_name.as_str(), &pc_files)
    {
        if let Some(pkg_meta) = crate::build::pkg_config::query_pkg_config_metadata(
            &module_name,
            pkg_config_path,
            &install_dir,
            Some(&pc_rel_path),
            scope,
        ) {
            for warning in &pkg_meta.warnings {
                let diagnostic = match warning {
                    crate::build::pkg_config::PkgConfigWarning::UnresolvedRequirement {
                        requirement_field,
                        module,
                    } => crate::ui::Diagnostic::warning("pkg-config requirement not resolved")
                        .field("package", package_name.as_str())
                        .field("declared in", *requirement_field)
                        .field("module", module.clone())
                        .message(format!("{warning}; its flags are not included"))
                        .help("install the module or make its .pc file discoverable through PKG_CONFIG_PATH"),
                };
                let mut stderr = std::io::stderr();
                let _ = crate::ui::emit(&mut stderr, &diagnostic);
            }
            for inc in pkg_meta.include_dirs {
                if !include_dirs.contains(&inc) {
                    include_dirs.push(inc);
                }
            }
            for link_dir in pkg_meta.link_directories {
                link_directories.insert(link_dir);
            }
            // Bare `-l` names cover libraries the inventory cannot see, such
            // as transitive private dependencies of a static library.
            for library in pkg_meta.link_libraries {
                let library = PathBuf::from(library);
                if !link_libraries.contains(&library) {
                    link_libraries.push(library);
                }
            }
            compile_options.extend(pkg_meta.compile_options);
            link_options.extend(pkg_meta.link_options);
        }
    }

    if PackageName::new(package_name.as_str()).is_err() {
        return Err(BuildError::SecurityViolation(format!(
            "validated installation contains an invalid package name '{package_name}'"
        )));
    }

    Ok(AppDependency {
        name: package_name.as_str().to_string(),
        version: validated.package_id.version().clone(),
        fingerprint: validated.fingerprint.hex_digest().to_string(),
        install_dir,
        include_dirs,
        link_directories: link_directories.into_iter().collect(),
        link_libraries,
        runtime_directories,
        compile_options,
        link_options,
    })
}

/// Derives include roots from the installed inventory.
///
/// A header under an `include/` component maps to the directory ending at that
/// `include/` component (`prefix/include`). Any other layout falls back to the
/// installation root so the header remains reachable with a relative include.
fn derive_include_dirs(install_dir: &Path, files: &[InstalledFile]) -> Vec<PathBuf> {
    let mut roots = BTreeSet::new();

    for file in files {
        if file.file_type != InstalledFileType::Header {
            continue;
        }

        let mut accumulator = PathBuf::new();
        let mut found_include_root = None;
        for component in file.relative_path.components() {
            accumulator.push(component);
            if component.as_os_str() == "include" {
                found_include_root = Some(install_dir.join(&accumulator));
                break;
            }
        }

        roots.insert(found_include_root.unwrap_or_else(|| install_dir.to_path_buf()));
    }

    roots.into_iter().collect()
}

/// Derives the link libraries and runtime directories from the installed inventory.
///
/// Static libraries are preferred when a package installs both static and shared
/// variants. Shared library parents are returned as runtime directories so the
/// generated build tree can record an RPATH.
fn derive_link_libraries(
    install_dir: &Path,
    files: &[InstalledFile],
) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let mut static_libs = Vec::new();
    let mut shared_libs = Vec::new();

    for file in files {
        match file.file_type {
            InstalledFileType::StaticLibrary => {
                static_libs.push(install_dir.join(&file.relative_path));
            }
            InstalledFileType::SharedLibrary => {
                shared_libs.push(install_dir.join(&file.relative_path));
            }
            _ => {}
        }
    }

    static_libs.sort();
    shared_libs.sort();

    if !static_libs.is_empty() {
        return (static_libs, Vec::new());
    }

    let mut runtime_dirs = BTreeSet::new();
    for lib in &shared_libs {
        if let Some(parent) = lib.parent() {
            runtime_dirs.insert(parent.to_path_buf());
        }
    }

    (shared_libs, runtime_dirs.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::BuildFingerprint;
    use crate::build::metadata::BuildProfile;
    use crate::dependency::Dependency;
    use crate::install::{CURRENT_INSTALL_METADATA_VERSION, InstallMetadata};
    use crate::lock::{LockedPackage, Lockfile, PackageSource};
    use crate::package::PackageId;
    use std::fs;

    fn temp_dir(prefix: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "crux_build_dependency_{prefix}_{}_{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_install(
        project_root: &Path,
        name: &str,
        version: &str,
        profile: BuildProfile,
        files: &[(&str, InstalledFileType)],
        seed: u8,
    ) -> BuildFingerprint {
        let fingerprint = BuildFingerprint::new(format!("sha256:{seed:064x}")).unwrap();
        let install_dir = project_root
            .join(".crux/installed")
            .join(name)
            .join(version)
            .join(fingerprint.hex_digest());
        fs::create_dir_all(&install_dir).unwrap();

        let mut installed_files = Vec::new();
        for (relative, file_type) in files {
            let path = install_dir.join(relative);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(&path, b"content").unwrap();
            installed_files.push(InstalledFile {
                relative_path: PathBuf::from(relative),
                file_type: *file_type,
                size_bytes: 7,
            });
        }

        let metadata = InstallMetadata {
            format_version: CURRENT_INSTALL_METADATA_VERSION,
            package_name: name.to_string(),
            package_version: version.to_string(),
            fingerprint: fingerprint.clone(),
            profile,
            installed_files,
            total_size_bytes: 7,
            success: true,
            installed_at: None,
        };
        fs::write(
            install_dir.join(crate::install::INSTALL_METADATA_FILENAME),
            toml::to_string_pretty(&metadata).unwrap(),
        )
        .unwrap();
        fingerprint
    }

    fn locked(name: &str, version: &str, dependencies: &[&str]) -> LockedPackage {
        let name = PackageName::new(name).unwrap();
        let version = semver::Version::parse(version).unwrap();
        let mut pkg = LockedPackage::new(name.clone(), version, PackageSource::registry("default"));
        pkg.dependencies = dependencies
            .iter()
            .map(|dep| {
                PackageId::new(
                    PackageName::new(*dep).unwrap(),
                    semver::Version::parse("1.0.0").unwrap(),
                )
            })
            .collect();
        pkg
    }

    #[test]
    fn test_empty_direct_dependencies_produce_empty_plan() {
        let root = temp_dir("empty");
        let lockfile = Lockfile::new();
        let plan = plan_app_dependencies(&root, &lockfile, &[], BuildProfile::Debug).unwrap();
        assert!(plan.is_empty());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn test_missing_lockfile_entry_is_actionable() {
        let root = temp_dir("missing");
        let lockfile = Lockfile::new();
        let deps = vec![Dependency::try_new("fmt", "^11").unwrap()];
        let err = plan_app_dependencies(&root, &lockfile, &deps, BuildProfile::Debug).unwrap_err();
        let message = err.to_string();
        assert!(message.contains("crux.lock"), "{message}");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn test_plan_orders_dependents_before_dependencies_and_prefers_static() {
        let root = temp_dir("order");
        write_install(
            &root,
            "appdep",
            "1.0.0",
            BuildProfile::Debug,
            &[
                ("include/appdep/appdep.h", InstalledFileType::Header),
                ("lib/libappdep.a", InstalledFileType::StaticLibrary),
                ("lib/libappdep.so", InstalledFileType::SharedLibrary),
            ],
            1,
        );
        write_install(
            &root,
            "leaf",
            "1.0.0",
            BuildProfile::Debug,
            &[
                ("include/leaf/leaf.h", InstalledFileType::Header),
                ("lib/libleaf.a", InstalledFileType::StaticLibrary),
            ],
            2,
        );

        let mut lockfile = Lockfile::new();
        lockfile.packages = vec![
            locked("appdep", "1.0.0", &["leaf"]),
            locked("leaf", "1.0.0", &[]),
        ];
        lockfile.packages.sort();
        let deps = vec![Dependency::try_new("appdep", "^1").unwrap()];

        let plan = plan_app_dependencies(&root, &lockfile, &deps, BuildProfile::Debug).unwrap();
        assert_eq!(plan.len(), 2);
        assert_eq!(plan.dependencies[0].name, "appdep");
        assert_eq!(plan.dependencies[1].name, "leaf");
        assert!(
            plan.dependencies[0]
                .include_dirs
                .iter()
                .any(|p| { p.ends_with("include") && p.to_string_lossy().contains("/appdep/") }),
            "unexpected include dirs: {:?}",
            plan.dependencies[0].include_dirs
        );
        assert_eq!(plan.dependencies[0].link_libraries.len(), 1);
        assert!(
            plan.dependencies[0].link_libraries[0]
                .to_string_lossy()
                .ends_with("libappdep.a")
        );
        assert!(plan.dependencies[0].runtime_directories.is_empty());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn test_shared_only_package_populates_runtime_directories() {
        let root = temp_dir("shared");
        write_install(
            &root,
            "shared",
            "1.0.0",
            BuildProfile::Release,
            &[
                ("include/shared/shared.h", InstalledFileType::Header),
                ("lib/libshared.so", InstalledFileType::SharedLibrary),
            ],
            3,
        );
        let mut lockfile = Lockfile::new();
        lockfile.packages = vec![locked("shared", "1.0.0", &[])];
        let deps = vec![Dependency::try_new("shared", "1").unwrap()];
        let plan = plan_app_dependencies(&root, &lockfile, &deps, BuildProfile::Release).unwrap();
        assert_eq!(plan.dependencies[0].link_libraries.len(), 1);
        assert_eq!(plan.dependencies[0].runtime_directories.len(), 1);
        let _ = fs::remove_dir_all(root);
    }

    fn ordered(graph: &[(&str, &[&str])], direct: &[&str]) -> Vec<String> {
        let graph: BTreeMap<&str, &[&str]> = graph.iter().copied().collect();
        link_order(direct.iter().copied(), |name| {
            graph.get(name).map(|deps| deps.to_vec())
        })
        .unwrap()
    }

    #[test]
    fn shared_dependencies_follow_every_dependent() {
        let diamond: &[(&str, &[&str])] = &[("aaa", &["zed"]), ("bbb", &["zed"]), ("zed", &[])];
        assert_eq!(ordered(diamond, &["aaa", "bbb"]), ["aaa", "bbb", "zed"]);

        // A direct dependency that is also a transitive one of a later package.
        let late: &[(&str, &[&str])] = &[("aaa", &[]), ("bbb", &["ccc"]), ("ccc", &["aaa"])];
        assert_eq!(ordered(late, &["aaa", "bbb"]), ["bbb", "ccc", "aaa"]);

        // A tree keeps the order it had before.
        let tree: &[(&str, &[&str])] = &[("a", &["x"]), ("b", &["y"]), ("x", &[]), ("y", &[])];
        assert_eq!(ordered(tree, &["a", "b"]), ["a", "x", "b", "y"]);

        assert_eq!(
            link_order(["gone"].into_iter(), |_| None),
            Err("gone".to_string())
        );
    }
}
