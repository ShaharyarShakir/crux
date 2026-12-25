//! Workspaces: several Crux projects sharing one resolution, one `crux.lock`
//! and one `.crux` directory.
//!
//! A root `crux.toml` declares `[workspace] members = [...]`. Every command
//! that works on a lockfile or on build outputs asks [`Layout`] where they
//! live; outside a workspace that is the project directory itself, exactly as
//! before.

use super::manifest::{
    MANIFEST_FILENAME, Manifest, ManifestError, parse_dependency_value, parse_manifest_with,
};
use crate::core::paths::is_safe_relative_path;
use crate::package::{Dependency, PackageId, PackageName};
use crate::resolution::PackageSource;
use crate::resolution::lockfile::{LOCKFILE_FILENAME, Lockfile};
use crate::resolution::source::{DirectSource, normalize_direct_path, relative_source_path};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

/// The relative path of the workspace root as a member of itself.
const ROOT_MEMBER: &str = ".";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawWorkspace {
    members: Vec<String>,
    #[serde(default)]
    exclude: Vec<String>,
    #[serde(default)]
    dependencies: BTreeMap<String, toml::Value>,
}

/// One project of a workspace.
#[derive(Debug, Clone)]
pub struct WorkspaceMember {
    /// Path relative to the workspace root, `.` for the root itself.
    pub path: String,
    /// Canonical member directory.
    pub dir: PathBuf,
    /// The member's manifest, with inherited dependencies filled in. Relative
    /// `path` sources are relative to `dir`.
    pub manifest: Manifest,
}

impl WorkspaceMember {
    pub fn name(&self) -> &str {
        self.manifest.package.name.as_str()
    }

    pub fn is_root(&self) -> bool {
        self.path == ROOT_MEMBER
    }
}

/// A loaded and validated workspace.
#[derive(Debug, Clone)]
pub struct Workspace {
    /// Canonical root directory.
    pub root: PathBuf,
    /// Members sorted by path.
    pub members: Vec<WorkspaceMember>,
}

fn error(message: impl Into<String>) -> ManifestError {
    ManifestError::Workspace(message.into())
}

/// The `[workspace]` table of the manifest in `dir`, if it has one.
fn workspace_table(dir: &Path) -> Result<Option<RawWorkspace>, ManifestError> {
    let path = dir.join(MANIFEST_FILENAME);
    let Ok(content) = fs::read_to_string(&path) else {
        return Ok(None);
    };
    let mut table = match toml::from_str::<toml::Table>(&content) {
        Ok(table) => table,
        // A broken workspace root must not make its members look standalone,
        // which would give them lockfiles of their own.
        Err(err)
            if content
                .lines()
                .any(|line| line.trim_start().starts_with("[workspace")) =>
        {
            return Err(error(format!(
                "failed to parse '{}': {err}",
                path.display()
            )));
        }
        Err(_) => return Ok(None),
    };
    let Some(value) = table.remove("workspace") else {
        return Ok(None);
    };
    value.try_into().map(Some).map_err(|err| {
        error(format!(
            "invalid [workspace] in '{}': {err}",
            path.display()
        ))
    })
}

/// A validated `members` or `exclude` entry: the normalized relative path and
/// whether it ends in the `*` glob.
fn parse_entry(key: &str, entry: &str) -> Result<(String, bool), ManifestError> {
    let invalid = |why: &str| error(format!("invalid {key} entry '{entry}': {why}"));
    let path = Path::new(entry);
    if entry.is_empty() {
        return Err(invalid("it is empty"));
    }
    if path.is_absolute() || entry.starts_with('/') {
        return Err(invalid("absolute paths are not allowed"));
    }
    if !is_safe_relative_path(path) {
        return Err(invalid("'..' is not allowed"));
    }
    // These would change the meaning of the generated CMake that names them.
    if entry
        .chars()
        .any(|c| c.is_control() || matches!(c, '"' | '$' | ';' | '\\'))
    {
        return Err(invalid("it contains a character that is not allowed"));
    }
    let mut parts: Vec<String> = path
        .components()
        .filter_map(|component| match component {
            Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    let glob = key == "members" && parts.last().is_some_and(|part| part == "*");
    if glob {
        parts.pop();
    }
    if parts
        .iter()
        .any(|part| part.contains(['*', '?', '[', ']', '{', '}']))
    {
        return Err(invalid(
            "the only supported glob is a whole final '*' component of a 'members' entry",
        ));
    }
    let joined = if parts.is_empty() {
        ROOT_MEMBER.to_string()
    } else {
        parts.join("/")
    };
    Ok((joined, glob))
}

fn is_excluded(path: &str, exclude: &[String]) -> bool {
    exclude.iter().any(|entry| {
        path == entry
            || path
                .strip_prefix(entry.as_str())
                .is_some_and(|rest| rest.starts_with('/'))
    })
}

/// Canonicalizes `relative` below `root`, refusing to leave it.
fn contained(root: &Path, relative: &str) -> Result<PathBuf, ManifestError> {
    let canonical = fs::canonicalize(root.join(relative))
        .map_err(|err| error(format!("member '{relative}' cannot be read: {err}")))?;
    if !canonical.starts_with(root) {
        return Err(error(format!(
            "member '{relative}' resolves to '{}', outside the workspace root (symbolic link)",
            canonical.display()
        )));
    }
    Ok(canonical)
}

/// The member paths a `[workspace]` table selects, sorted.
fn expand_members(root: &Path, table: &RawWorkspace) -> Result<BTreeSet<String>, ManifestError> {
    let exclude = table
        .exclude
        .iter()
        .map(|entry| parse_entry("exclude", entry).map(|(path, _)| path))
        .collect::<Result<Vec<_>, _>>()?;

    let mut explicit = BTreeSet::new();
    let mut paths = BTreeSet::new();
    for entry in &table.members {
        let (path, glob) = parse_entry("members", entry)?;
        if !glob {
            if !explicit.insert(path.clone()) {
                return Err(error(format!("member '{entry}' is listed twice")));
            }
            if !is_excluded(&path, &exclude) {
                paths.insert(path);
            }
            continue;
        }
        if !root.join(&path).is_dir() {
            continue;
        }
        let base = contained(root, &path)?;
        for child in fs::read_dir(base)? {
            let child = child?;
            let name = child.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if name.starts_with('.') {
                continue;
            }
            let member = if path == ROOT_MEMBER {
                name.to_string()
            } else {
                format!("{path}/{name}")
            };
            if root.join(&member).join(MANIFEST_FILENAME).is_file()
                && !is_excluded(&member, &exclude)
            {
                parse_entry("members", &member)?;
                paths.insert(member);
            }
        }
    }
    Ok(paths)
}

/// `[workspace.dependencies]` of `root`, with `path` sources relative to it.
fn shared_dependency(
    table: &RawWorkspace,
    name: &str,
) -> Result<Option<Dependency>, ManifestError> {
    let Some(value) = table.dependencies.get(name) else {
        return Ok(None);
    };
    parse_dependency_value(name, value.clone())
        .map(Some)
        .map_err(|err| error(format!("[workspace.dependencies] {err}")))
}

/// Re-expresses a relative `path` source declared in `from` relative to `to`.
fn rebase(dep: &Dependency, from: &Path, to: &Path) -> Result<Dependency, ManifestError> {
    let Some(DirectSource::Path { path }) = dep.source().and_then(|source| source.direct()) else {
        return Ok(dep.clone());
    };
    if Path::new(&path).is_absolute() || from == to {
        return Ok(dep.clone());
    }
    let joined = from.join(&path);
    // Follow links as acquisition will; a missing directory is reported there.
    let target = fs::canonicalize(&joined).unwrap_or_else(|_| normalize_direct_path(&joined));
    let relative = relative_source_path(to, &target).ok_or_else(|| {
        error(format!(
            "path dependency '{}' cannot be expressed relative to '{}'",
            dep.name(),
            to.display()
        ))
    })?;
    let source = PackageSource::try_path(&relative).map_err(|err| error(err.to_string()))?;
    Ok(Dependency::new(dep.name().clone(), dep.version_req().clone()).with_source(source))
}

/// Parses a manifest of the workspace whose table is `table`.
fn parse_member(
    content: &str,
    dir: &Path,
    root: &Path,
    table: &RawWorkspace,
) -> Result<Manifest, ManifestError> {
    parse_manifest_with(content, &|name| {
        let dep = shared_dependency(table, name)?.ok_or_else(|| {
            error(format!(
                "dependency '{name}' is inherited with 'workspace = true' but is not in \
                 [workspace.dependencies]"
            ))
        })?;
        rebase(&dep, root, dir)
    })
    .map(|parsed| parsed.manifest)
}

/// Whether the workspace at `root` lists the canonical directory `dir`.
fn lists(root: &Path, table: &RawWorkspace, dir: &Path) -> bool {
    let Ok(exclude) = table
        .exclude
        .iter()
        .map(|entry| parse_entry("exclude", entry).map(|(path, _)| path))
        .collect::<Result<Vec<_>, _>>()
    else {
        // Invalid entries are reported by loading the workspace.
        return true;
    };
    let allowed = |path: &str| !is_excluded(path, &exclude);
    table.members.iter().any(|entry| {
        let Ok((path, glob)) = parse_entry("members", entry) else {
            return false;
        };
        if !glob {
            return allowed(&path) && fs::canonicalize(root.join(&path)).is_ok_and(|m| m == dir);
        }
        let Ok(children) = fs::read_dir(root.join(&path)) else {
            return false;
        };
        children.flatten().any(|child| {
            let name = child.file_name().to_string_lossy().into_owned();
            let member = if path == ROOT_MEMBER {
                name.clone()
            } else {
                format!("{path}/{name}")
            };
            !name.starts_with('.')
                && allowed(&member)
                && fs::canonicalize(child.path()).is_ok_and(|m| m == dir)
        })
    })
}

/// The root of the workspace the canonical directory `dir` belongs to: the
/// nearest ancestor workspace if it lists `dir`, otherwise `dir` itself when
/// it declares a workspace.
fn find_root(dir: &Path) -> Result<Option<(PathBuf, RawWorkspace)>, ManifestError> {
    if !dir.join(MANIFEST_FILENAME).is_file() {
        return Ok(None);
    }
    for ancestor in dir.ancestors().skip(1) {
        if let Some(table) = workspace_table(ancestor)? {
            if lists(ancestor, &table, dir) {
                return Ok(Some((ancestor.to_path_buf(), table)));
            }
            break;
        }
    }
    Ok(workspace_table(dir)?.map(|table| (dir.to_path_buf(), table)))
}

/// The dependency `name` as a manifest in `dir` inherits it.
pub(crate) fn inherited_dependency(dir: &Path, name: &str) -> Result<Dependency, ManifestError> {
    let not_a_member = || {
        error(format!(
            "dependency '{name}' uses 'workspace = true', but '{}' is not a workspace member",
            dir.display()
        ))
    };
    let dir = fs::canonicalize(dir).map_err(|_| not_a_member())?;
    let (root, table) = find_root(&dir)?.ok_or_else(not_a_member)?;
    let dep = shared_dependency(&table, name)?.ok_or_else(|| {
        error(format!(
            "dependency '{name}' is inherited with 'workspace = true' but is not in \
             [workspace.dependencies]"
        ))
    })?;
    rebase(&dep, &root, &dir)
}

impl Workspace {
    /// The workspace `dir` belongs to, and which member it is. `None` means
    /// `dir` is a standalone project (or no project at all). The member is
    /// `None` at a virtual root.
    pub fn discover(dir: &Path) -> Result<Option<(Workspace, Option<usize>)>, ManifestError> {
        let Ok(dir) = fs::canonicalize(dir) else {
            return Ok(None);
        };
        let Some((root, table)) = find_root(&dir)? else {
            return Ok(None);
        };
        let workspace = Self::load_table(root, &table)?;
        let current = workspace.members.iter().position(|m| m.dir == dir);
        Ok(Some((workspace, current)))
    }

    /// Loads the workspace declared by `root/crux.toml`, if it declares one.
    pub fn load(root: &Path) -> Result<Option<Workspace>, ManifestError> {
        let Some(table) = workspace_table(root)? else {
            return Ok(None);
        };
        Self::load_table(fs::canonicalize(root)?, &table).map(Some)
    }

    fn load_table(root: PathBuf, table: &RawWorkspace) -> Result<Workspace, ManifestError> {
        for name in table.dependencies.keys() {
            shared_dependency(table, name)?;
        }
        let mut paths = expand_members(&root, table)?;

        let root_content = fs::read_to_string(root.join(MANIFEST_FILENAME))?;
        let root_table: toml::Table = toml::from_str(&root_content)?;
        if root_table.contains_key("project") || root_table.contains_key("package") {
            paths.insert(ROOT_MEMBER.to_string());
        } else if paths.contains(ROOT_MEMBER) {
            return Err(error(
                "the root is listed as a member but has no [project] or [package] section",
            ));
        } else {
            // A virtual root declares nothing but the workspace.
            if let Some(key) = root_table.keys().find(|key| *key != "workspace") {
                return Err(error(format!(
                    "a root without [project] or [package] cannot declare '{key}'"
                )));
            }
        }

        let mut members: Vec<WorkspaceMember> = Vec::new();
        for path in paths {
            let dir = contained(&root, &path)?;
            if !dir.join(MANIFEST_FILENAME).is_file() {
                return Err(error(format!("member '{path}' has no {MANIFEST_FILENAME}")));
            }
            contained(&root, &format!("{path}/{MANIFEST_FILENAME}"))?;
            if let Some(other) = members.iter().find(|m| m.dir == dir) {
                return Err(error(format!(
                    "members '{}' and '{path}' are the same directory",
                    other.path
                )));
            }
            if path != ROOT_MEMBER && workspace_table(&dir)?.is_some() {
                return Err(error(format!(
                    "nested workspaces are not supported: member '{path}' declares [workspace]"
                )));
            }
            let content = fs::read_to_string(dir.join(MANIFEST_FILENAME))?;
            let manifest = parse_member(&content, &dir, &root, table)
                .map_err(|err| error(format!("member '{path}': {err}")))?;
            if let Some(other) = members
                .iter()
                .find(|m| m.manifest.package.name == manifest.package.name)
            {
                return Err(error(format!(
                    "members '{}' and '{path}' are both named '{}'",
                    other.path, manifest.package.name
                )));
            }
            members.push(WorkspaceMember {
                path,
                dir,
                manifest,
            });
        }
        if members.is_empty() {
            return Err(error("the workspace has no members"));
        }
        Ok(Workspace { root, members })
    }

    /// Member names in member order, for messages.
    pub fn member_names(&self) -> String {
        self.members
            .iter()
            .map(|m| m.name())
            .collect::<Vec<_>>()
            .join(", ")
    }

    pub fn member_index(&self, name: &str) -> Option<usize> {
        self.members.iter().position(|m| m.name() == name)
    }

    /// Every member's dependencies with the member that declares each, `path`
    /// sources relative to the root. `replacing` substitutes one member's
    /// declarations, for edits that are not written yet.
    pub fn root_dependencies(
        &self,
        replacing: Option<(usize, &[Dependency])>,
    ) -> Result<Vec<(PackageId, Dependency)>, ManifestError> {
        let mut roots = Vec::new();
        let mut sources: BTreeMap<PackageName, (&WorkspaceMember, Option<PackageSource>)> =
            BTreeMap::new();
        for (index, member) in self.members.iter().enumerate() {
            let dependencies = match replacing {
                Some((replaced, dependencies)) if replaced == index => dependencies,
                _ => &member.manifest.dependencies,
            };
            for dep in dependencies {
                let dep = rebase(dep, &member.dir, &self.root)?;
                let source = dep.source().cloned();
                match sources.get(dep.name()) {
                    None => {
                        sources.insert(dep.name().clone(), (member, source));
                    }
                    Some((other, other_source)) if *other_source != source => {
                        let describe = |source: &Option<PackageSource>| {
                            source
                                .as_ref()
                                .map_or("the registry".to_string(), ToString::to_string)
                        };
                        return Err(error(format!(
                            "conflicting sources for dependency '{}':\n  - member '{}' uses {}\n  \
                             - member '{}' uses {}",
                            dep.name(),
                            other.name(),
                            describe(other_source),
                            member.name(),
                            describe(&source)
                        )));
                    }
                    Some(_) => {}
                }
                roots.push((member.manifest.package.id(), dep));
            }
        }
        Ok(roots)
    }

    /// Lockfiles in member directories, which the workspace does not use.
    pub fn ignored_lockfiles(&self) -> Vec<String> {
        self.members
            .iter()
            .filter(|m| !m.is_root() && m.dir.join(LOCKFILE_FILENAME).exists())
            .map(|m| format!("{}/{LOCKFILE_FILENAME}", m.path))
            .collect()
    }
}

/// The dependencies the lockfile in `dir` has to cover, with the package that
/// declares each, and whether they come from a workspace. `None` when there is
/// no manifest.
pub(crate) struct RootSet {
    pub roots: Vec<(PackageId, Dependency)>,
    pub workspace_members: Option<usize>,
}

pub(crate) fn root_set(dir: &Path) -> Result<Option<RootSet>, ManifestError> {
    let manifest_path = dir.join(MANIFEST_FILENAME);
    if !manifest_path.is_file() {
        return Ok(None);
    }
    if let Some(workspace) = Workspace::load(dir)? {
        return Ok(Some(RootSet {
            roots: workspace.root_dependencies(None)?,
            workspace_members: Some(workspace.members.len()),
        }));
    }
    let manifest = Manifest::load_from_path(&manifest_path)?;
    let id = manifest.package.id();
    Ok(Some(RootSet {
        roots: manifest
            .dependencies
            .into_iter()
            .map(|dep| (id.clone(), dep))
            .collect(),
        workspace_members: None,
    }))
}

/// A workspace member as far as file locations are concerned.
#[derive(Debug, Clone)]
struct MemberLocation {
    name: String,
    is_root: bool,
    dependencies: Vec<PackageName>,
}

/// Where the shared files of the project in one directory live.
#[derive(Debug, Clone)]
pub(crate) struct Layout {
    /// Directory of `crux.lock`, `.crux` and relative locked `path` sources.
    pub root: PathBuf,
    member: Option<MemberLocation>,
}

impl Layout {
    /// The layout for commands run on `project_dir`. Outside a workspace the
    /// root is `project_dir` as given.
    pub(crate) fn of(project_dir: &Path) -> Result<Self, ManifestError> {
        Ok(match Workspace::discover(project_dir)? {
            None => Self {
                root: project_dir.to_path_buf(),
                member: None,
            },
            Some((workspace, current)) => Self {
                member: current.map(|index| {
                    let member = &workspace.members[index];
                    MemberLocation {
                        name: member.name().to_string(),
                        is_root: member.is_root(),
                        dependencies: member
                            .manifest
                            .dependencies
                            .iter()
                            .map(|dep| dep.name().clone())
                            .collect(),
                    }
                }),
                root: workspace.root,
            },
        })
    }

    /// The name of a member other than the root, whose outputs are kept apart.
    pub(crate) fn nested_member(&self) -> Option<&str> {
        self.member
            .as_ref()
            .filter(|member| !member.is_root)
            .map(|member| member.name.as_str())
    }

    /// `.crux`-relative directory of dependency builds and installations.
    pub(crate) fn deps_state(&self, target: Option<&str>) -> String {
        match (target, self.nested_member()) {
            (None, _) => ".crux".to_string(),
            (Some(target), None) => format!(".crux/targets/{target}"),
            // Members declare their targets, so equal names need not mean
            // equal toolchains.
            (Some(target), Some(member)) => {
                format!(".crux/members/{member}/targets/{target}")
            }
        }
    }

    pub(crate) fn deps_state_dir(&self, target: Option<&str>) -> PathBuf {
        let mut dir = self.root.clone();
        dir.extend(self.deps_state(target).split('/'));
        dir
    }

    /// Directory of the application's own build outputs.
    pub(crate) fn app_state_dir(&self, target: Option<&str>) -> PathBuf {
        match (target, self.nested_member()) {
            (None, Some(member)) => self.root.join(".crux").join("members").join(member),
            _ => self.deps_state_dir(target),
        }
    }

    /// The names of the locked packages this member depends on, directly or
    /// not. `None` when `project_dir` is not a member: everything applies.
    pub(crate) fn member_packages(&self, lockfile: &Lockfile) -> Option<BTreeSet<PackageName>> {
        let member = self.member.as_ref()?;
        let mut pending = member.dependencies.clone();
        let mut found = BTreeSet::new();
        while let Some(name) = pending.pop() {
            if let Some(locked) = lockfile.packages.iter().find(|p| p.name == name)
                && found.insert(name)
            {
                pending.extend(locked.dependencies.iter().map(|d| d.name().clone()));
            }
        }
        Some(found)
    }

    /// The part of `lockfile` that applies to this member.
    pub(crate) fn scoped(&self, lockfile: &Lockfile) -> Lockfile {
        let mut scoped = lockfile.clone();
        if let Some(names) = self.member_packages(lockfile) {
            scoped.packages.retain(|p| names.contains(&p.name));
        }
        scoped
    }
}
