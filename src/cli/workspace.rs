//! `-p/--package` and `--workspace`, and running commands inside a workspace.
//!
//! Outside a workspace nothing here changes what a command does.

use crate::cli::args::{Action, LockArgs, RegistryAction};
use crate::cli::commands;
use crate::cli::{CliError, load_catalog_for_dependency_edits};
use crate::package::{Dependency, PackageId, PackageName};
use crate::project::manifest::{MANIFEST_FILENAME, Manifest, ProjectLanguage};
use crate::project::workspace::{Layout, Workspace};
use crate::resolution::lockfile::{LOCKFILE_FILENAME, check_lockfile_sync};
use std::collections::BTreeSet;
use std::io::Write;
use std::path::Path;

/// The members named on the command line.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Selection {
    pub package: Option<String>,
    pub all: bool,
}

impl Selection {
    fn is_empty(&self) -> bool {
        self.package.is_none() && !self.all
    }
}

/// Removes `-p/--package <member>` and `--workspace` from the arguments of the
/// commands that take them. Like `--target`, not past `--`.
pub(crate) fn take_selection(mut args: Vec<String>) -> Result<(Selection, Vec<String>), CliError> {
    let accepts = match args.first().map(String::as_str) {
        Some("check" | "lock" | "resolve" | "build" | "run" | "install" | "add" | "remove") => true,
        Some("integrate") => args.get(1).is_some_and(|arg| arg == "cmake"),
        _ => false,
    };
    let mut selection = Selection::default();
    let mut index = 1;
    while accepts && index < args.len() && args[index] != "--" {
        let arg = args[index].clone();
        let value = if arg == "--workspace" {
            args.remove(index);
            selection.all = true;
            continue;
        } else if arg == "-p" || arg == "--package" {
            args.remove(index);
            if args.get(index).is_none_or(|value| value.starts_with('-')) {
                return Err(CliError::MissingArgumentValue(arg));
            }
            args.remove(index)
        } else if let Some(value) = arg
            .strip_prefix("--package=")
            .or_else(|| arg.strip_prefix("-p="))
        {
            args.remove(index);
            value.to_string()
        } else {
            index += 1;
            continue;
        };
        if value.is_empty() {
            return Err(CliError::MissingArgumentValue("--package".to_string()));
        }
        if selection.package.replace(value).is_some() {
            return Err(CliError::General(
                "error: --package can be given only once".to_string(),
            ));
        }
    }
    if selection.all && selection.package.is_some() {
        return Err(CliError::General(
            "error: '--package' cannot be combined with '--workspace'".to_string(),
        ));
    }
    Ok((selection, args))
}

fn fail<E: Write>(stderr: &mut E, message: impl std::fmt::Display) -> CliError {
    writeln!(stderr, "error: {message}").ok();
    CliError::General(format!("error: {message}"))
}

/// [`Layout::of`] for a command.
pub(crate) fn layout_of<E: Write>(project_dir: &Path, stderr: &mut E) -> Result<Layout, CliError> {
    Layout::of(project_dir).map_err(|err| fail(stderr, err))
}

/// What a lockfile has to cover, and how to name it in progress output.
pub(crate) struct Roots {
    pub heading: String,
    pub roots: Vec<(PackageId, Dependency)>,
}

fn standalone_roots(manifest: &Manifest, dependencies: &[Dependency]) -> Roots {
    let id = manifest.package.id();
    Roots {
        heading: format!("'{}' ({})", manifest.package.name, manifest.package.version),
        roots: dependencies
            .iter()
            .map(|dep| (id.clone(), dep.clone()))
            .collect(),
    }
}

fn workspace_roots(
    workspace: &Workspace,
    replacing: Option<(usize, &[Dependency])>,
) -> Result<Roots, crate::project::ManifestError> {
    Ok(Roots {
        heading: format!("workspace ({} members)", workspace.members.len()),
        roots: workspace.root_dependencies(replacing)?,
    })
}

/// The roots of the manifest in `project_dir`: its own dependencies, or those
/// of every member when it is a workspace root.
pub(crate) fn read_roots(project_dir: &Path) -> Result<Roots, crate::project::ManifestError> {
    match Workspace::load(project_dir)? {
        Some(workspace) => workspace_roots(&workspace, None),
        None => Manifest::load_from_path(&project_dir.join(MANIFEST_FILENAME))
            .map(|manifest| standalone_roots(&manifest, &manifest.dependencies)),
    }
}

/// [`read_roots`] for a command that requires a manifest.
pub(crate) fn load_roots<E: Write>(project_dir: &Path, stderr: &mut E) -> Result<Roots, CliError> {
    let manifest_path = project_dir.join(MANIFEST_FILENAME);
    if !manifest_path.is_file() {
        writeln!(
            stderr,
            "error: manifest not found at '{}'",
            manifest_path.display()
        )?;
        return Err(CliError::Io(format!(
            "manifest not found at '{}'",
            manifest_path.display()
        )));
    }
    read_roots(project_dir).map_err(|err| {
        writeln!(stderr, "{err}").ok();
        CliError::Io(err.to_string())
    })
}

/// [`load_roots`] with the dependencies of the project in `project_dir`
/// replaced by `dependencies`, which are not written yet.
pub(crate) fn edited_roots<E: Write>(
    project_dir: &Path,
    manifest: &Manifest,
    dependencies: &[Dependency],
    stderr: &mut E,
) -> Result<Roots, CliError> {
    Workspace::discover(project_dir)
        .and_then(|found| match found {
            Some((workspace, Some(index))) => {
                workspace_roots(&workspace, Some((index, dependencies)))
            }
            _ => Ok(standalone_roots(manifest, dependencies)),
        })
        .map_err(|err| fail(stderr, err))
}

struct Selected {
    workspace: Workspace,
    /// The one member chosen, by `-p` or by running in its directory.
    chosen: Option<usize>,
}

impl Selected {
    /// The chosen member, or all of them.
    fn members(&self) -> Vec<usize> {
        match self.chosen {
            Some(index) => vec![index],
            None => (0..self.workspace.members.len()).collect(),
        }
    }

    /// The directory of the chosen member, or the root.
    fn dir(&self) -> &Path {
        match self.chosen {
            Some(index) => &self.workspace.members[index].dir,
            None => &self.workspace.root,
        }
    }

    fn one<E: Write>(&self, command: &str, stderr: &mut E) -> Result<&Path, CliError> {
        match self.chosen {
            Some(index) => Ok(&self.workspace.members[index].dir),
            None => Err(fail(
                stderr,
                format!(
                    "'crux {command}' needs one member: use -p <member> (members: {})",
                    self.workspace.member_names()
                ),
            )),
        }
    }

    fn direct_dependencies(&self) -> Option<BTreeSet<PackageName>> {
        self.chosen.map(|index| {
            self.workspace.members[index]
                .manifest
                .dependencies
                .iter()
                .map(|dep| dep.name().clone())
                .collect()
        })
    }
}

/// Runs `action` if it has to be handled as part of a workspace. `None` leaves
/// it to the ordinary, single-project path.
pub(crate) fn dispatch<W: Write, E: Write>(
    action: &Action,
    selection: &Selection,
    target: Option<&str>,
    stdout: &mut W,
    stderr: &mut E,
) -> Option<Result<(), CliError>> {
    let relevant = match action {
        Action::Run(args) if args.is_adhoc() => {
            return (!selection.is_empty()).then(|| {
                Err(fail(
                    stderr,
                    "-p and --workspace cannot be used with --bin or --sources",
                ))
            });
        }
        Action::Check
        | Action::Lock(_)
        | Action::LockCheck
        | Action::Resolve
        | Action::Build { .. }
        | Action::Run(_)
        | Action::Install { .. }
        | Action::IntegrateCmake { .. }
        | Action::Add(_)
        | Action::Remove(_)
        | Action::Fetch { .. } => true,
        Action::Registry(registry) => !matches!(registry, RegistryAction::Help),
        _ => false,
    };
    if !relevant {
        return None;
    }
    let current_dir = std::env::current_dir().ok()?;
    let found = match Workspace::discover(&current_dir) {
        Ok(found) => found,
        Err(err) => return Some(Err(fail(stderr, err))),
    };
    let Some((workspace, current)) = found else {
        return (!selection.is_empty()).then(|| {
            Err(fail(
                stderr,
                "-p and --workspace need a workspace: no crux.toml with [workspace] lists this \
                 directory",
            ))
        });
    };
    let chosen = match &selection.package {
        Some(name) => match workspace.member_index(name) {
            Some(index) => Some(index),
            None => {
                return Some(Err(fail(
                    stderr,
                    format!(
                        "no workspace member named '{name}' (members: {})",
                        workspace.member_names()
                    ),
                )));
            }
        },
        None if selection.all => None,
        None => current,
    };
    let selected = Selected { workspace, chosen };
    for lockfile in selected.workspace.ignored_lockfiles() {
        writeln!(
            stderr,
            "warning: ignoring '{lockfile}': the workspace uses the crux.lock at its root"
        )
        .ok();
    }
    Some(run(action, selection, &selected, target, stdout, stderr))
}

/// Writes the shared lockfile if it is missing, or, when several members are
/// about to be built, out of date.
fn sync_lockfile<W: Write, E: Write>(
    root: &Path,
    check_current: bool,
    stdout: &mut W,
    stderr: &mut E,
) -> Result<(), CliError> {
    if root.join(LOCKFILE_FILENAME).is_file() {
        if !check_current {
            return Ok(());
        }
        let (catalog, _) = load_catalog_for_dependency_edits(root, &[], stderr)?;
        if check_lockfile_sync(root, &catalog).is_ok() {
            return Ok(());
        }
    }
    writeln!(
        stdout,
        "Lockfile is missing or out of date; resolving dependencies..."
    )?;
    commands::run_lock(root, &LockArgs { update: false }, stdout, stderr)?;
    writeln!(stdout)?;
    Ok(())
}

fn run<W: Write, E: Write>(
    action: &Action,
    selection: &Selection,
    selected: &Selected,
    target: Option<&str>,
    stdout: &mut W,
    stderr: &mut E,
) -> Result<(), CliError> {
    let workspace = &selected.workspace;
    let root = workspace.root.as_path();
    match action {
        Action::Check => {
            let members = selected.members();
            let several = members.len() > 1;
            let mut result = Ok(());
            for (position, index) in members.into_iter().enumerate() {
                let member = &workspace.members[index];
                if several {
                    if position > 0 {
                        writeln!(stdout)?;
                    }
                    writeln!(stdout, "Member '{}' ({})", member.name(), member.path)?;
                }
                result = result.and(commands::run_check(&member.dir, stdout, stderr));
            }
            result
        }
        // One lockfile covers every member, whichever one was named.
        Action::Lock(args) => commands::run_lock(root, args, stdout, stderr),
        Action::LockCheck => commands::run_lock_check(root, stdout, stderr),
        Action::Resolve => commands::resolve::run_resolve_for(
            root,
            selected.direct_dependencies().as_ref(),
            stdout,
            stderr,
        ),
        Action::Build {
            package,
            profile,
            force,
            verbose,
        } => {
            if package.is_some() {
                return commands::build::run_build_for(
                    selected.dir(),
                    package.as_deref(),
                    *profile,
                    *force,
                    *verbose,
                    target,
                    stdout,
                    stderr,
                );
            }
            let members = selected.members();
            let several = members.len() > 1;
            // A library builds what is locked, and may come before any
            // application that would have written the lockfile.
            if members
                .iter()
                .any(|&index| !workspace.members[index].manifest.is_project)
            {
                sync_lockfile(root, several, stdout, stderr)?;
            }
            for (position, index) in members.into_iter().enumerate() {
                let member = &workspace.members[index];
                if several {
                    if position > 0 {
                        writeln!(stdout)?;
                    }
                    writeln!(
                        stdout,
                        "Building member '{}' ({})",
                        member.name(),
                        member.path
                    )?;
                    if member.manifest.is_project
                        && member.manifest.language == Some(ProjectLanguage::Other)
                    {
                        writeln!(stdout, "Skipped: language 'other' is not compiled by Crux")?;
                        continue;
                    }
                }
                commands::build::run_build_for(
                    &member.dir,
                    None,
                    *profile,
                    *force,
                    *verbose,
                    target,
                    stdout,
                    stderr,
                )?;
            }
            Ok(())
        }
        Action::Run(args) => {
            if selection.all {
                return Err(fail(stderr, "'crux run' runs one member, not --workspace"));
            }
            let dir = selected.one("run", stderr)?;
            commands::run::run_run_for(dir, args, target, stdout, stderr)
        }
        Action::Install {
            package,
            profile,
            force,
            locked,
        } => {
            if package.is_some() {
                return commands::install::run_install_for(
                    selected.dir(),
                    package.as_deref(),
                    *profile,
                    *force,
                    *locked,
                    target,
                    &mut *stdout,
                    &mut *stderr,
                );
            }
            for index in selected.members() {
                commands::install::run_install_for(
                    &workspace.members[index].dir,
                    None,
                    *profile,
                    *force,
                    *locked,
                    target,
                    &mut *stdout,
                    &mut *stderr,
                )?;
            }
            Ok(())
        }
        Action::IntegrateCmake {
            package,
            profile,
            output,
            locked,
        } => commands::integrate::run_integrate_cmake_for(
            selected.dir(),
            package.as_deref(),
            *profile,
            output.as_deref(),
            *locked,
            target,
            stdout,
            stderr,
        ),
        Action::Add(args) => {
            if selection.all {
                return Err(fail(stderr, "'crux add' edits one member, not --workspace"));
            }
            let dir = selected.one("add", stderr)?;
            commands::run_add(dir, args, stdout, stderr)
        }
        Action::Remove(args) => {
            if selection.all {
                return Err(fail(
                    stderr,
                    "'crux remove' edits one member, not --workspace",
                ));
            }
            let dir = selected.one("remove", stderr)?;
            commands::run_remove(dir, args, stdout, stderr)
        }
        Action::Fetch { package, force } => {
            commands::run_fetch(root, package.as_deref(), *force, stdout, stderr)
        }
        Action::Registry(RegistryAction::List) => commands::run_registry_list(Some(root), stdout),
        Action::Registry(RegistryAction::Add { name, url }) => {
            commands::run_registry_add(Some(root), name, url, stdout, stderr)
        }
        Action::Registry(RegistryAction::Update { name }) => {
            commands::run_registry_update(Some(root), name, stdout, stderr)
        }
        _ => unreachable!("dispatch() passes only the commands handled above"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn take(args: &[&str]) -> Result<(Selection, Vec<String>), CliError> {
        take_selection(args.iter().map(|a| a.to_string()).collect())
    }

    #[test]
    fn selection_is_taken_only_where_it_applies() {
        let (selection, rest) = take(&["build", "-p", "server", "--release"]).unwrap();
        assert_eq!(selection.package.as_deref(), Some("server"));
        assert_eq!(rest, ["build", "--release"]);
        assert!(take(&["lock", "--workspace"]).unwrap().0.all);
        assert_eq!(
            take(&["integrate", "cmake", "--package=a"])
                .unwrap()
                .0
                .package,
            Some("a".to_string())
        );

        // `import -p` is its own path option, and `--` ends Crux's arguments.
        for args in [
            &["import", "-p", "dir"][..],
            &["run", "--", "-p", "x", "--workspace"],
        ] {
            let (selection, rest) = take(args).unwrap();
            assert!(selection.is_empty());
            assert_eq!(rest, args);
        }
        for args in [
            &["build", "-p"][..],
            &["build", "-p", "--release"],
            &["build", "--package="],
            &["build", "-p", "a", "-p", "b"],
            &["build", "-p", "a", "--workspace"],
        ] {
            assert!(take(args).is_err(), "{args:?}");
        }
    }
}
