//! Implementation of the `crux resolve` command.

use crate::cli::CliError;
use crate::cli::load_active_catalog;
use crate::cli::workspace::{Roots, load_roots};
use crate::package::PackageName;
use crate::resolution::resolver::Resolver;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::Path;

pub fn run_resolve<W1: Write, W2: Write>(
    project_dir: &Path,
    stdout: &mut W1,
    stderr: &mut W2,
) -> Result<(), CliError> {
    run_resolve_for(project_dir, None, stdout, stderr)
}

/// [`run_resolve`], listing only what is reachable from `only` when given. The
/// whole workspace is still resolved, so versions match the lockfile's.
pub(crate) fn run_resolve_for<W1: Write, W2: Write>(
    project_dir: &Path,
    only: Option<&BTreeSet<PackageName>>,
    stdout: &mut W1,
    stderr: &mut W2,
) -> Result<(), CliError> {
    let Roots { heading, roots } = load_roots(project_dir, stderr)?;

    let (catalog, note) = load_active_catalog(project_dir, stderr)?;

    writeln!(stdout, "Resolving dependencies for {heading}...")?;
    if let Some(n) = note {
        writeln!(stdout, "{n}")?;
    }

    if roots.is_empty() {
        writeln!(stdout, "No dependencies declared in crux.toml.")?;
        writeln!(stdout, "Status: Success (0 packages resolved)")?;
        return Ok(());
    }

    let resolver = Resolver::new(&catalog);

    match resolver.resolve_roots(&roots, &BTreeMap::new()) {
        Ok(graph) => {
            let mut reachable = BTreeSet::new();
            let mut pending: Vec<&PackageName> = only.into_iter().flatten().collect();
            while let Some(name) = pending.pop() {
                if let Some(pkg) = graph.packages.get(name)
                    && reachable.insert(name)
                {
                    pending.extend(pkg.dependencies.iter().map(|d| d.name()));
                }
            }
            let listed = graph
                .packages
                .values()
                .filter(|pkg| only.is_none() || reachable.contains(&pkg.name))
                .collect::<Vec<_>>();
            writeln!(stdout, "\nResolved {} dependencies:", listed.len())?;
            for pkg in listed {
                writeln!(stdout, "  {} {} ({})", pkg.name, pkg.version, pkg.source)?;
            }
            writeln!(stdout, "\nStatus: Success")?;
            Ok(())
        }
        Err(err) => {
            writeln!(stderr, "\nStatus: Resolution Failed")?;
            writeln!(stderr, "error: {err}")?;
            Err(CliError::Resolution(Box::new(err)))
        }
    }
}
