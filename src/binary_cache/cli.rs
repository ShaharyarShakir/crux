//! `crux cache`: key generation, export and verification.

use super::BinaryCacheError;
use super::config::BinaryCacheConfig;
use super::entry::Manifest;
use super::keys::{PrivateKey, TrustedKey, generate, public_key_path};
use super::location::Location;
use super::publish::{Exported, export};
use super::restore::{entry_path, open_entry};
use crate::build::BuildProfile;
use crate::cli::CliError;
use crate::cli::workspace::layout_of;
use crate::core::filesystem::unique_temp_suffix;
use crate::install::read_binary_cache_origin;
use crate::integrate::validation::validate_installation_in;
use crate::resolution::DirectSource;
use crate::resolution::lockfile::{LOCKFILE_FILENAME, Lockfile};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

pub const CACHE_HELP_MESSAGE: &str = "\
crux-cache — Signed prebuilt dependency installations

Usage:
    crux cache keygen <key-file>
    crux cache push <directory> --key <key-file> [--profile <name>] [package]
    crux cache verify <directory> [--trusted-key <public-key>]...

Commands:
    keygen    Create an Ed25519 key pair: <key-file> (mode 0600) and <key-file>.pub
    push      Export this project's installed dependencies to a cache directory
    verify    Check the signature, archive and files of every entry of a cache

Options:
    --key <file>         Private key that signs pushed entries
    --profile <name>     Installations to push (debug or release; defaults to release)
    --trusted-key <key>  Key to verify against, besides those in binary-cache.toml
    -h, --help           Print help
";

/// A parsed `crux cache` command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CacheAction {
    Help,
    Keygen {
        path: PathBuf,
    },
    Push {
        directory: PathBuf,
        key: PathBuf,
        profile: BuildProfile,
        package: Option<String>,
    },
    Verify {
        directory: PathBuf,
        trusted_keys: Vec<String>,
    },
}

/// Parses the arguments after `crux cache`.
pub fn parse<T: AsRef<str>>(args: &[T]) -> Result<CacheAction, CliError> {
    let mut args = args.iter().map(|arg| arg.as_ref());
    let Some(command) = args.next() else {
        return Ok(CacheAction::Help);
    };
    let unexpected = |arg: &str| CliError::UnexpectedArgument(arg.to_string());
    let missing = |what: &str| CliError::MissingArgumentValue(what.to_string());
    if matches!(command, "-h" | "--help") {
        return Ok(CacheAction::Help);
    }
    if !matches!(command, "keygen" | "push" | "verify") {
        return Err(unexpected(command));
    }

    let mut positional = Vec::new();
    let mut key = None;
    let mut profile = BuildProfile::Release;
    let mut trusted_keys = Vec::new();
    while let Some(arg) = args.next() {
        match arg {
            "-h" | "--help" => return Ok(CacheAction::Help),
            "--key" if command == "push" => {
                key = Some(PathBuf::from(args.next().ok_or_else(|| missing(arg))?));
            }
            "--profile" if command == "push" => {
                profile = match args.next().ok_or_else(|| missing(arg))? {
                    "debug" => BuildProfile::Debug,
                    "release" => BuildProfile::Release,
                    other => {
                        return Err(CliError::General(format!(
                            "invalid build profile '{other}', supported: debug, release"
                        )));
                    }
                };
            }
            "--trusted-key" if command == "verify" => {
                trusted_keys.push(args.next().ok_or_else(|| missing(arg))?.to_string());
            }
            option if option.starts_with('-') => return Err(unexpected(option)),
            value => positional.push(value),
        }
    }
    let mut positional = positional.into_iter();
    let first = positional.next();
    let second = positional.next().filter(|_| command == "push");
    if let Some(extra) = positional.next() {
        return Err(unexpected(extra));
    }
    let first = first.ok_or_else(|| {
        missing(if command == "keygen" {
            "<key-file>"
        } else {
            "<directory>"
        })
    })?;
    Ok(match command {
        "keygen" => CacheAction::Keygen { path: first.into() },
        "verify" => CacheAction::Verify {
            directory: first.into(),
            trusted_keys,
        },
        _ => CacheAction::Push {
            directory: first.into(),
            key: key.ok_or_else(|| missing("--key"))?,
            profile,
            package: second.map(str::to_string),
        },
    })
}

fn fail<E: Write>(stderr: &mut E, message: impl std::fmt::Display) -> CliError {
    writeln!(stderr, "error: {message}").ok();
    CliError::General(format!("error: {message}"))
}

/// Runs a `crux cache` command in `project_dir`.
pub fn run<W: Write, E: Write>(
    project_dir: &Path,
    action: &CacheAction,
    stdout: &mut W,
    stderr: &mut E,
) -> Result<(), CliError> {
    match action {
        CacheAction::Help => stdout.write_all(CACHE_HELP_MESSAGE.as_bytes())?,
        CacheAction::Keygen { path } => {
            let path = project_dir.join(path);
            let public = generate(&path).map_err(|err| fail(stderr, err))?;
            writeln!(stdout, "Private key: {} (keep it secret)", path.display())?;
            writeln!(stdout, "Public key:  {}", public_key_path(&path).display())?;
            writeln!(stdout, "Key id:      {}", public.id())?;
            writeln!(
                stdout,
                "Consumers add this to 'trusted_keys' in their binary-cache.toml:\n  {}",
                fs::read_to_string(public_key_path(&path))?.trim()
            )?;
        }
        CacheAction::Push {
            directory,
            key,
            profile,
            package,
        } => push(
            project_dir,
            directory,
            key,
            *profile,
            package.as_deref(),
            stdout,
            stderr,
        )?,
        CacheAction::Verify {
            directory,
            trusted_keys,
        } => verify(project_dir, directory, trusted_keys, stdout, stderr)?,
    }
    Ok(())
}

fn push<W: Write, E: Write>(
    project_dir: &Path,
    directory: &Path,
    key: &Path,
    profile: BuildProfile,
    package: Option<&str>,
    stdout: &mut W,
    stderr: &mut E,
) -> Result<(), CliError> {
    if directory.to_string_lossy().contains("://") {
        return Err(fail(
            stderr,
            "push writes only to a directory; upload it to a static host yourself",
        ));
    }
    let directory = project_dir.join(directory);
    let key = PrivateKey::load(&project_dir.join(key)).map_err(|err| fail(stderr, err))?;
    // Arguments are relative to the current directory. In a workspace the
    // lockfile and installations are the root's.
    let layout = layout_of(project_dir, stderr)?;
    let root = layout.root.as_path();
    let lockfile_path = root.join(LOCKFILE_FILENAME);
    let lockfile = Lockfile::load_from_path(&lockfile_path).map_err(|err| {
        fail(
            stderr,
            format!("cannot read '{}': {err}", lockfile_path.display()),
        )
    })?;
    // Without a name, a member exports what it depends on, as `install` does.
    let scoped = match package {
        Some(_) => lockfile,
        None => layout.scoped(&lockfile),
    };
    let packages: Vec<_> = scoped
        .packages
        .iter()
        .filter(|locked| package.is_none_or(|name| locked.name.as_str() == name))
        .collect();
    if let Some(name) = package
        && packages.is_empty()
    {
        return Err(fail(stderr, format!("'{name}' is not in crux.lock")));
    }

    let (mut pushed, mut skipped, mut refused) = (0, 0, 0);
    for locked in packages {
        let label = format!("{} {}", locked.name, locked.version);
        if matches!(locked.source.direct(), Some(DirectSource::Path { .. })) {
            writeln!(stdout, "  [skipped] {label} (local path source)")?;
            skipped += 1;
            continue;
        }
        let installation = validate_installation_in(
            &root.join(".crux"),
            locked.name.as_str(),
            &locked.version.to_string(),
            profile,
        );
        let installation = match installation {
            Ok(installation) => installation,
            Err(err) => {
                writeln!(stderr, "error: cannot push '{label}': {err}")?;
                refused += 1;
                continue;
            }
        };
        if read_binary_cache_origin(&installation.install_dir).is_some() {
            writeln!(stdout, "  [skipped] {label} (came from a binary cache)")?;
            skipped += 1;
            continue;
        }
        match export(&installation, root, &directory, &key) {
            Ok(exported) => {
                let (status, key) = match &exported {
                    Exported::Written(key) => ("pushed", key),
                    Exported::Unchanged(key) => ("unchanged", key),
                };
                writeln!(stdout, "  [{status}] {label} (cache key {key})")?;
                pushed += 1;
            }
            Err(err @ BinaryCacheError::Unpublishable(_)) => {
                writeln!(stderr, "error: refusing to publish '{label}': {err}")?;
                refused += 1;
            }
            Err(err) => return Err(fail(stderr, format!("cannot push '{label}': {err}"))),
        }
    }
    writeln!(
        stdout,
        "\n{pushed} in the cache, {skipped} skipped, {refused} refused."
    )?;
    if refused > 0 {
        return Err(CliError::General(format!(
            "error: {refused} installation(s) were not published"
        )));
    }
    Ok(())
}

/// The sorted subdirectories of `dir`, leaving out unfinished entries.
fn subdirectories(dir: &Path) -> std::io::Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if entry.path().is_dir() && !name.starts_with('.') {
            names.push(name);
        }
    }
    names.sort();
    Ok(names)
}

fn verify<W: Write, E: Write>(
    project_dir: &Path,
    directory: &Path,
    trusted_keys: &[String],
    stdout: &mut W,
    stderr: &mut E,
) -> Result<(), CliError> {
    let mut keys = BinaryCacheConfig::load(&layout_of(project_dir, stderr)?.root)
        .map_err(|err| fail(stderr, err))?
        .trusted_keys;
    for key in trusted_keys {
        keys.push(TrustedKey::parse(key).map_err(|err| fail(stderr, err))?);
    }
    if keys.is_empty() {
        return Err(fail(
            stderr,
            "no trusted key: pass --trusted-key or set 'trusted_keys' in binary-cache.toml",
        ));
    }
    let root = project_dir.join(directory);
    let entries = root.join("v1");
    if !entries.is_dir() {
        return Err(fail(
            stderr,
            format!("'{}' is not a binary cache directory", root.display()),
        ));
    }

    let cache = Location::Directory(root);
    let (mut good, mut bad) = (0, 0);
    let listing = |dir: &Path| subdirectories(dir).map_err(|err| CliError::Io(err.to_string()));
    for name in listing(&entries)? {
        for version in listing(&entries.join(&name))? {
            for digest in listing(&entries.join(&name).join(&version))? {
                let relative = format!("v1/{name}/{version}/{digest}");
                let staging =
                    std::env::temp_dir().join(format!("crux_verify_{}", unique_temp_suffix()));
                fs::create_dir(&staging)?;
                let placed = |manifest: &Manifest| {
                    let expected = entry_path(
                        &manifest.package_name,
                        &manifest.package_version,
                        &manifest.cache_key,
                    );
                    if expected == relative {
                        Ok(())
                    } else {
                        Err(BinaryCacheError::Rejected(format!(
                            "the entry belongs at '{expected}'"
                        )))
                    }
                };
                let checked = open_entry(&cache, &relative, &keys, &staging, &placed);
                let _ = fs::remove_dir_all(&staging);
                match checked {
                    Ok(Some(manifest)) => {
                        writeln!(
                            stdout,
                            "  [ok]  {name} {version} (key {})",
                            manifest.public_key_id
                        )?;
                        good += 1;
                    }
                    Ok(None) => {
                        writeln!(stderr, "error: {relative}: the entry has no manifest")?;
                        bad += 1;
                    }
                    Err(err) => {
                        writeln!(stderr, "error: {relative}: {err}")?;
                        bad += 1;
                    }
                }
            }
        }
    }
    writeln!(stdout, "\n{good} valid, {bad} invalid.")?;
    if bad > 0 {
        return Err(CliError::General(format!(
            "error: {bad} invalid cache entries"
        )));
    }
    Ok(())
}
