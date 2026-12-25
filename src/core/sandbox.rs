//! Turns a [`Command`] into one that runs confined by the operating system:
//! `bwrap` on Linux, a `sandbox-exec` profile on macOS. What may be read and
//! written is decided by the caller.
//!
//! The launcher is given an argument vector; no shell is involved.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

/// What a confined process can see. Everything else does not exist for it on
/// Linux, and cannot be opened on macOS.
#[derive(Debug, Clone, Default)]
pub(crate) struct Confinement {
    /// Visible, not writable.
    pub read_only: BTreeSet<PathBuf>,
    /// `(host path, path inside)`, writable.
    pub writable: Vec<(PathBuf, PathBuf)>,
    /// Symbolic links to recreate, as `path -> target`. Linux only.
    pub links: BTreeMap<PathBuf, PathBuf>,
    pub working_dir: PathBuf,
}

/// The `bwrap` arguments of `confinement`, up to and including `--`.
///
/// Parents are mounted before their children, and writable paths after
/// read-only ones, so that a later mount never hides an earlier one that
/// matters.
pub(crate) fn bwrap_arguments(confinement: &Confinement) -> Vec<OsString> {
    let mut args: Vec<OsString> = [
        // Includes the network namespace: there is only a down loopback.
        "--unshare-all",
        "--die-with-parent",
        "--new-session",
        "--proc",
        "/proc",
        "--dev",
        "/dev",
        "--tmpfs",
        "/tmp",
    ]
    .into_iter()
    .map(OsString::from)
    .collect();
    let mut push = |option: &str, first: &Path, second: &Path| {
        args.push(option.into());
        args.push(first.into());
        args.push(second.into());
    };
    for (path, target) in &confinement.links {
        push("--symlink", target, path);
    }
    for path in &confinement.read_only {
        push("--ro-bind", path, path);
    }
    for (host, inside) in &confinement.writable {
        push("--bind", host, inside);
    }
    // The root is a private tmpfs; make a stray write fail instead of being
    // silently discarded.
    args.extend(["--remount-ro", "/", "--chdir"].map(OsString::from));
    args.push(confinement.working_dir.clone().into());
    args.push("--".into());
    args
}

/// A string literal of the `sandbox-exec` profile language.
fn profile_string(path: &Path) -> Result<String, String> {
    let text = path
        .to_str()
        .filter(|text| !text.chars().any(char::is_control))
        .ok_or_else(|| {
            format!(
                "path '{}' cannot be written into a sandbox profile",
                path.display()
            )
        })?;
    Ok(format!(
        "\"{}\"",
        text.replace('\\', "\\\\").replace('"', "\\\"")
    ))
}

/// The `sandbox-exec` profile of `confinement`: everything is denied unless
/// listed, which leaves no network access. Paths must be canonical, as the
/// kernel matches resolved paths. Writable paths are used at their host
/// location, as macOS cannot remount them.
pub(crate) fn macos_profile(confinement: &Confinement) -> Result<String, String> {
    let mut read = String::new();
    for path in &confinement.read_only {
        read.push_str(&format!("\n    (subpath {})", profile_string(path)?));
    }
    let mut write = String::new();
    for (host, _) in &confinement.writable {
        write.push_str(&format!("\n    (subpath {})", profile_string(host)?));
    }
    Ok(format!(
        "(version 1)\n\
         (deny default)\n\
         (allow process-exec)\n\
         (allow process-fork)\n\
         (allow signal (target same-sandbox))\n\
         (allow sysctl-read)\n\
         (allow file-read-metadata)\n\
         (allow file-read*\n    (literal \"/\")\n    (subpath \"/dev\"){read}{write})\n\
         (allow file-write*\n    (literal \"/dev/null\"){write})\n"
    ))
}

/// The environment of a confined run of `command`: the variables of this
/// process that `inherit` accepts, then what `command` itself sets or removes.
pub(crate) fn confined_environment(
    command: &Command,
    inherit: impl Fn(&str) -> bool,
) -> BTreeMap<OsString, OsString> {
    let mut environment: BTreeMap<OsString, OsString> = std::env::vars_os()
        .filter(|(key, _)| key.to_str().is_some_and(&inherit))
        .collect();
    for (key, value) in command.get_envs() {
        match value {
            Some(value) => environment.insert(key.into(), value.into()),
            None => environment.remove(key),
        };
    }
    environment
}

/// `launcher <prefix..> <command>`, with exactly `environment`.
pub(crate) fn launch(
    launcher: &Path,
    prefix: Vec<OsString>,
    command: &Command,
    environment: BTreeMap<OsString, OsString>,
) -> Command {
    let mut wrapped = Command::new(launcher);
    wrapped
        .args(prefix)
        .arg(command.get_program())
        .args(command.get_args())
        .env_clear()
        .envs(environment);
    wrapped
}

#[cfg(test)]
mod tests {
    use super::*;

    fn confinement() -> Confinement {
        Confinement {
            read_only: BTreeSet::from(["/usr".into(), "/src/a \"b\"\\c".into()]),
            writable: vec![("/build/copy".into(), "/src/pkg".into())],
            links: BTreeMap::from([("/bin".into(), "usr/bin".into())]),
            working_dir: "/build/dir".into(),
        }
    }

    #[test]
    fn the_bwrap_policy_is_isolated_and_ordered() {
        let args: Vec<String> = bwrap_arguments(&confinement())
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let line = args.join(" ");
        assert!(line.starts_with(
            "--unshare-all --die-with-parent --new-session --proc /proc --dev /dev --tmpfs /tmp \
             --symlink usr/bin /bin --ro-bind "
        ));
        assert!(line.ends_with(
            "--ro-bind /usr /usr --bind /build/copy /src/pkg --remount-ro / --chdir /build/dir --"
        ));
        assert!(!line.contains("--share-net"));
    }

    #[test]
    fn the_macos_profile_denies_by_default_and_quotes_paths() {
        let profile = macos_profile(&confinement()).unwrap();
        assert!(profile.starts_with("(version 1)\n(deny default)\n"));
        assert!(!profile.contains("network"), "nothing allows it: {profile}");
        assert!(
            profile.contains(r#"(subpath "/src/a \"b\"\\c")"#),
            "{profile}"
        );
        let writes = profile.split("(allow file-write*").nth(1).unwrap();
        assert!(writes.contains(r#"(subpath "/build/copy")"#));
        assert!(!writes.contains("/usr"));

        let mut bad = confinement();
        bad.read_only.insert("/a\n(allow default)".into());
        assert!(macos_profile(&bad).is_err());
    }

    #[test]
    fn only_accepted_and_explicit_variables_reach_the_process() {
        let mut command = Command::new("cmake");
        command.env("EXPLICIT", "1").env_remove("PATH");
        let environment = confined_environment(&command, |key| key == "PATH");
        assert_eq!(
            environment,
            BTreeMap::from([("EXPLICIT".into(), "1".into())])
        );
    }
}
