//! The sandbox policy of package builds: what the configure, compile and
//! install steps of a dependency may see. [`crate::core::sandbox`] enforces it.
//!
//! A [`Sandbox`] exists only when sandboxing is on. Without one, every build
//! step runs exactly as it does otherwise.

use crate::core::sandbox::{
    Confinement, bwrap_arguments, confined_environment, launch, macos_profile,
};
use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

/// Part of the fingerprint of a sandboxed build. Raise it when the policy
/// changes what a build can observe.
const POLICY_VERSION: &str = "1";

/// Added to the report of a step that failed inside the sandbox.
pub(crate) const FAILURE_HINT: &str = "hint: this step ran in the Crux build sandbox: network \
access and writes outside the build directory are blocked, and most files and environment \
variables are hidden. Use --no-sandbox only for a package you trust.";

/// Directories of the operating system and its toolchains.
const SYSTEM_DIRS: [&str; 11] = [
    "/usr",
    "/bin",
    "/sbin",
    "/lib",
    "/lib32",
    "/lib64",
    "/libx32",
    "/nix/store",
    "/run/current-system",
    // The dynamic linker cache and Debian-style tool alternatives.
    "/etc/alternatives",
    "/etc/ld.so.cache",
];

const LINUX_EXTRA_DIRS: [&str; 2] = ["/etc/ld.so.conf", "/etc/ld.so.conf.d"];

const MACOS_DIRS: [&str; 6] = [
    "/System",
    "/Library/Developer",
    "/Applications/Xcode.app",
    "/opt/homebrew",
    "/private/etc",
    "/private/var/select",
];

/// Variables of this process a build step may inherit. Everything else,
/// credentials included, is dropped unless Crux sets it for the step.
fn inherited(key: &str) -> bool {
    const NAMES: [&str; 27] = [
        "PATH",
        "LANG",
        "LANGUAGE",
        // What toolchain selection reads, and so what is fingerprinted.
        "CC",
        "CXX",
        "CFLAGS",
        "CXXFLAGS",
        "LDFLAGS",
        "CMAKE_PREFIX_PATH",
        "PKG_CONFIG_PATH",
        "CMAKE_TOOLCHAIN_FILE",
        // Set by Nix development shells for their compiler wrappers.
        "NIX_CC",
        "NIX_BINTOOLS",
        "NIX_CFLAGS_COMPILE",
        "NIX_CFLAGS_LINK",
        "NIX_LDFLAGS",
        "NIX_HARDENING_ENABLE",
        "NIX_ENFORCE_NO_NATIVE",
        "NIX_ENFORCE_PURITY",
        "NIX_DONT_SET_RPATH",
        "NIX_NO_SELF_RPATH",
        "NIX_STORE",
        "NIX_BUILD_CORES",
        "NIXPKGS_CMAKE_PREFIX_PATH",
        "CMAKE_INCLUDE_PATH",
        "CMAKE_LIBRARY_PATH",
        "SOURCE_DATE_EPOCH",
    ];
    NAMES.contains(&key)
        || [
            "LC_",
            "NIX_CC_WRAPPER_",
            "NIX_BINTOOLS_WRAPPER_",
            "NIX_PKG_CONFIG_WRAPPER_",
        ]
        .iter()
        .any(|prefix| key.starts_with(prefix))
}

/// The sandbox of one command invocation.
#[derive(Debug, Default)]
pub(crate) struct Sandbox {
    launcher: OnceLock<Result<PathBuf, String>>,
}

impl Sandbox {
    /// Fingerprint inputs that keep sandboxed builds and installations apart
    /// from unsandboxed ones.
    pub(crate) fn fingerprint_fields() -> [(&'static str, &'static [u8]); 2] {
        [
            ("sandbox", b"on"),
            ("sandbox.policy", POLICY_VERSION.as_bytes()),
        ]
    }

    /// The program that confines a process, checked once by starting it.
    /// There is no fallback to an unconfined run.
    pub(crate) fn ensure_available(&self) -> Result<&Path, String> {
        self.launcher
            .get_or_init(probe)
            .as_deref()
            .map_err(Clone::clone)
    }
}

fn probe() -> Result<PathBuf, String> {
    let disable = "or turn the sandbox off with --no-sandbox";
    if cfg!(target_os = "macos") {
        let launcher = PathBuf::from("/usr/bin/sandbox-exec");
        let ran = Command::new(&launcher)
            .args(["-p", "(version 1)(allow default)", "/usr/bin/true"])
            .output();
        return match ran {
            Ok(output) if output.status.success() => Ok(launcher),
            _ => Err(format!("'{}' cannot be run; {disable}", launcher.display())),
        };
    }
    if !cfg!(target_os = "linux") {
        return Err(format!(
            "the build sandbox is not supported on {}; {disable}",
            std::env::consts::OS
        ));
    }
    let path = std::env::var_os("PATH");
    let launcher = find_on_path("bwrap", path.as_deref()).ok_or_else(|| {
        format!("'bwrap' was not found on PATH; install the bubblewrap package, {disable}")
    })?;
    let program = find_on_path("true", path.as_deref())
        .ok_or_else(|| "'true' was not found on PATH".to_string())?;
    let mut policy = Policy::new(path);
    policy.tool(&program);
    policy.confinement.working_dir = "/".into();
    let output = Command::new(&launcher)
        .args(bwrap_arguments(&policy.confinement))
        .arg(&program)
        .env_clear()
        .output()
        .map_err(|err| format!("'{}' cannot be run: {err}; {disable}", launcher.display()))?;
    if output.status.success() {
        return Ok(launcher);
    }
    Err(format!(
        "'{}' cannot start a sandbox ({}): {}\n\
         Unprivileged user namespaces may be disabled on this system (check \
         /proc/sys/user/max_user_namespaces, and on Ubuntu \
         kernel.apparmor_restrict_unprivileged_userns). Enable them for bwrap, {disable}",
        launcher.display(),
        output.status,
        String::from_utf8_lossy(&output.stderr).trim()
    ))
}

fn find_on_path(name: &str, path: Option<&OsStr>) -> Option<PathBuf> {
    std::env::split_paths(path?)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
}

/// `path` and every link it goes through.
fn link_chain(path: &Path) -> Vec<PathBuf> {
    let mut chain = vec![path.to_path_buf()];
    let mut current = path.to_path_buf();
    for _ in 0..32 {
        let Ok(target) = fs::read_link(&current) else {
            break;
        };
        let parent = current.parent().unwrap_or(Path::new("/"));
        current = crate::core::paths::normalize_path(&parent.join(target));
        chain.push(current.clone());
    }
    // Links among the parent directories.
    if let Ok(canonical) = fs::canonicalize(path)
        && !chain.contains(&canonical)
    {
        chain.push(canonical);
    }
    chain
}

/// A confinement being assembled.
pub(crate) struct Policy {
    confinement: Confinement,
    /// The `PATH` the confined step searches.
    path: Option<OsString>,
    home: Option<PathBuf>,
    /// Names the step inherits besides [`inherited`].
    also_inherit: BTreeSet<String>,
}

impl Policy {
    /// A confinement that sees only the operating system.
    pub(crate) fn new(path: Option<OsString>) -> Self {
        let mut confinement = Confinement::default();
        let extra: &[&str] = if cfg!(target_os = "macos") {
            &MACOS_DIRS
        } else {
            &LINUX_EXTRA_DIRS
        };
        for dir in SYSTEM_DIRS.iter().chain(extra) {
            let dir = Path::new(dir);
            match fs::read_link(dir) {
                Ok(target) if cfg!(target_os = "linux") => {
                    confinement.links.insert(dir.to_path_buf(), target);
                }
                _ => {
                    if let Ok(canonical) = fs::canonicalize(dir) {
                        confinement.read_only.insert(if cfg!(target_os = "macos") {
                            canonical
                        } else {
                            dir.to_path_buf()
                        });
                    }
                }
            }
        }
        Self {
            confinement,
            path,
            home: std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|home| home.is_absolute()),
            also_inherit: BTreeSet::new(),
        }
    }

    fn is_system(path: &Path) -> bool {
        SYSTEM_DIRS
            .iter()
            .chain(&LINUX_EXTRA_DIRS)
            .chain(&MACOS_DIRS)
            .any(|dir| path.starts_with(dir))
    }

    /// Whether making all of `path` visible would reveal far more than a
    /// toolchain: the home directory or a directory above it, or a shared one.
    fn is_broad(&self, path: &Path) -> bool {
        let shared = ["/", "/tmp", "/var", "/var/tmp", "/run", "/etc", "/private"];
        if shared.iter().any(|dir| path == Path::new(dir)) {
            return true;
        }
        self.home.as_deref().is_some_and(|home| {
            let canonical = fs::canonicalize(home).ok();
            [Some(home), canonical.as_deref()]
                .into_iter()
                .flatten()
                .any(|home| home.starts_with(path) || path == home.join(".local"))
        })
    }

    fn is_below_home(&self, path: &Path) -> bool {
        self.home
            .as_deref()
            .is_some_and(|home| path.starts_with(home))
    }

    /// Makes `path` visible, read-only.
    pub(crate) fn read_only(&mut self, path: &Path) {
        let Ok(path) = std::path::absolute(path) else {
            return;
        };
        if !path.exists() || Self::is_system(&path) {
            return;
        }
        let path = if cfg!(target_os = "macos") {
            fs::canonicalize(&path).unwrap_or(path)
        } else {
            path
        };
        self.confinement.read_only.insert(path);
    }

    /// Makes the installation around `dir`, a directory of programs or
    /// libraries, visible: the whole prefix when it holds only a toolchain.
    fn prefix(&mut self, prefix: &Path, dir: &Path) {
        if self.is_broad(prefix) {
            if !self.is_broad(dir) {
                self.read_only(dir);
            }
            // `~/.local` also holds keyrings and application data.
            if self
                .home
                .as_ref()
                .is_some_and(|h| prefix == h.join(".local"))
            {
                for name in ["lib", "lib64", "libexec", "include", "share/meson"] {
                    self.read_only(&prefix.join(name));
                }
                self.matching(&prefix.join("share"), |name| name.starts_with("cmake"));
            }
        } else if self.is_below_home(prefix) {
            // Only what a toolchain prefix conventionally holds, so that
            // files such as `~/.cargo/credentials.toml` stay hidden.
            if !self.is_broad(dir) {
                self.read_only(dir);
            }
            for name in [
                "bin",
                "sbin",
                "lib",
                "lib32",
                "lib64",
                "libexec",
                "include",
                "share",
                "sysroot",
                "pyvenv.cfg",
            ] {
                self.read_only(&prefix.join(name));
            }
            // Cross toolchains keep their target files under the triple.
            self.matching(prefix, |name| name.matches('-').count() >= 2);
        } else {
            self.read_only(prefix);
        }
    }

    fn matching(&mut self, dir: &Path, wanted: impl Fn(&str) -> bool) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            if entry.file_name().to_str().is_some_and(&wanted) && entry.path().is_dir() {
                self.read_only(&entry.path());
            }
        }
    }

    /// Makes a program and the installation it belongs to visible. A bare
    /// name is looked up on the step's `PATH`; an unknown one is ignored, as
    /// the step reports it itself.
    pub(crate) fn tool(&mut self, program: &Path) {
        self.tool_below(program, 0);
    }

    fn tool_below(&mut self, program: &Path, depth: u8) {
        let found = if program.components().count() > 1 {
            std::path::absolute(program).ok().filter(|p| p.is_file())
        } else {
            program
                .to_str()
                .and_then(|name| find_on_path(name, self.path.as_deref()))
        };
        let Some(found) = found else {
            return;
        };
        for hop in link_chain(&found) {
            if Self::is_system(&hop) {
                continue;
            }
            let Some(dir) = hop.parent() else {
                continue;
            };
            let in_bin = dir
                .file_name()
                .is_some_and(|n| n == "bin" || n == "sbin" || n == "libexec");
            match dir.parent().filter(|_| in_bin) {
                Some(prefix) => self.prefix(prefix, dir),
                None => self.prefix(dir, dir),
            }
            // A program directly in the home directory, for example.
            if self.is_broad(dir) {
                self.read_only(&hop);
            }
        }
        // A script also needs its interpreter.
        if depth == 0
            && let Some((interpreter, argument)) = shebang(&found)
        {
            self.tool_below(&interpreter, 1);
            if interpreter.ends_with("env")
                && let Some(name) = argument
            {
                self.tool_below(Path::new(&name), 1);
            }
        }
    }

    /// Makes the entries of a search path variable visible, such as
    /// `CMAKE_PREFIX_PATH`, which the user set and the fingerprint covers.
    pub(crate) fn search_path(&mut self, value: &OsStr) {
        let entries: Vec<PathBuf> = value
            .to_str()
            .map(|text| text.split([':', ';']).map(PathBuf::from).collect())
            .unwrap_or_default();
        for entry in entries.iter().filter(|e| e.is_absolute() && e.is_dir()) {
            let below = |parent: &str| entry.parent().is_some_and(|p| p.ends_with(parent));
            if entry.ends_with("pkgconfig") && (below("lib") || below("share")) {
                // The `.pc` files refer to the rest of their prefix.
                if let Some(prefix) = entry.ancestors().nth(2) {
                    self.prefix(prefix, entry);
                }
            } else if !self.is_broad(entry) {
                self.prefix(entry, entry);
            }
        }
    }

    pub(crate) fn inherit(&mut self, name: String) {
        self.also_inherit.insert(name);
    }

    /// Makes `host` writable at `inside`.
    pub(crate) fn writable(&mut self, host: &Path, inside: &Path) -> Result<(), String> {
        let host = self.narrow(host)?;
        let inside = self.narrow(inside)?;
        let host = if cfg!(target_os = "macos") {
            fs::canonicalize(&host).unwrap_or(host)
        } else {
            host
        };
        self.confinement.writable.push((host, inside));
        Ok(())
    }

    /// An absolute path that is not the home directory or above it.
    fn narrow(&self, path: &Path) -> Result<PathBuf, String> {
        let path = std::path::absolute(path).map_err(|err| err.to_string())?;
        let canonical = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        if self.is_broad(&path) || self.is_broad(&canonical) {
            return Err(format!(
                "'{}' cannot be a package source or build directory in the sandbox: it would \
                 expose your files",
                path.display()
            ));
        }
        Ok(path)
    }

    /// The confined form of `command`.
    pub(crate) fn wrap(
        &self,
        launcher: &Path,
        working_dir: &Path,
        command: &Command,
    ) -> Result<Command, String> {
        let mut confinement = self.confinement.clone();
        confinement.working_dir = std::path::absolute(working_dir).map_err(|e| e.to_string())?;
        let mut environment = confined_environment(command, |key| {
            inherited(key) || self.also_inherit.contains(key)
        });
        // Nothing of the user's home or temporary files is visible.
        let prefix = if cfg!(target_os = "macos") {
            // macOS has no private /tmp: keep temporary files in the build.
            let temporary = confinement.working_dir.join("crux-tmp");
            fs::create_dir_all(&temporary).map_err(|e| e.to_string())?;
            let temporary = fs::canonicalize(temporary).map_err(|e| e.to_string())?;
            environment.insert("HOME".into(), temporary.clone().into());
            environment.insert("TMPDIR".into(), temporary.into());
            vec!["-p".into(), macos_profile(&confinement)?.into()]
        } else {
            environment.insert("HOME".into(), "/tmp".into());
            environment.insert("TMPDIR".into(), "/tmp".into());
            bwrap_arguments(&confinement)
        };
        Ok(launch(launcher, prefix, command, environment))
    }
}

/// The confinement of one package's configure, compile or install step.
pub(crate) struct Jail {
    launcher: PathBuf,
    pub policy: Policy,
    build_dir: PathBuf,
}

impl Jail {
    /// Writable: `build_dir` and the private copy of `source_dir`, mounted at
    /// the source's path. The rest of the build root (logs, metadata) stays
    /// out of reach, because Crux itself writes there.
    pub(crate) fn new(
        sandbox: &Sandbox,
        source_dir: &Path,
        build_dir: &Path,
    ) -> Result<Self, String> {
        let launcher = sandbox.ensure_available()?.to_path_buf();
        let mut policy = Policy::new(std::env::var_os("PATH"));
        let root = build_dir.parent().ok_or("build directory has no parent")?;
        for tool in ["ninja", "make", "gmake", "pkg-config"] {
            policy.tool(Path::new(tool));
        }
        if let Some(pkg_config) = std::env::var_os("PKG_CONFIG") {
            policy.tool(Path::new(&pkg_config));
        }
        policy.read_only(&root.join("crux-toolchain.cmake"));
        policy.read_only(&root.join("pkgconfig"));
        policy.writable(build_dir, build_dir)?;
        if cfg!(target_os = "macos") {
            // No remounting: the source itself, read-only.
            policy.read_only(source_dir);
        } else {
            let copy = source_copy(root);
            if !copy.is_dir() {
                copy_source(source_dir, &copy)
                    .map_err(|err| format!("cannot copy the package source: {err}"))?;
            }
            policy.writable(&copy, source_dir)?;
        }
        Ok(Self {
            launcher,
            policy,
            build_dir: build_dir.to_path_buf(),
        })
    }

    pub(crate) fn wrap(&self, command: &Command) -> Result<Command, String> {
        self.policy.wrap(&self.launcher, &self.build_dir, command)
    }
}

/// The interpreter a script names, and its first argument.
fn shebang(path: &Path) -> Option<(PathBuf, Option<String>)> {
    let mut start = [0u8; 256];
    let read = fs::File::open(path).ok()?.read(&mut start).ok()?;
    let line = start[..read].strip_prefix(b"#!")?;
    let line = std::str::from_utf8(line.split(|b| *b == b'\n').next()?).ok()?;
    let mut words = line.split_whitespace();
    let interpreter = PathBuf::from(words.next()?);
    Some((interpreter, words.next().map(str::to_string)))
}

/// The private copy of the source a sandboxed build sees at the source's own
/// path, in the package's build root. Some build scripts write into their
/// source tree; this keeps the shared source cache untouched.
pub(crate) fn source_copy(build_root: &Path) -> PathBuf {
    build_root.join("source")
}

/// Replaces `destination` with a copy of `source`. Links are copied as links.
pub(crate) fn copy_source(source: &Path, destination: &Path) -> io::Result<()> {
    if fs::symlink_metadata(destination).is_ok() {
        fs::remove_dir_all(destination)?;
    }
    let source = fs::canonicalize(source)?;
    copy_tree(&source, destination)
}

fn copy_tree(source: &Path, destination: &Path) -> io::Result<()> {
    fs::create_dir_all(destination)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let (from, to) = (entry.path(), destination.join(entry.file_name()));
        let kind = entry.file_type()?;
        if kind.is_dir() {
            // A project that is its own package holds the build root.
            if entry.file_name() != ".crux" {
                copy_tree(&from, &to)?;
            }
        } else if kind.is_symlink() {
            #[cfg(unix)]
            std::os::unix::fs::symlink(fs::read_link(&from)?, &to)?;
        } else if kind.is_file() {
            fs::copy(&from, &to)?;
            let metadata = entry.metadata()?;
            let mut permissions = metadata.permissions();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                permissions.set_mode(permissions.mode() | 0o200);
            }
            fs::set_permissions(&to, permissions)?;
            fs::File::options()
                .write(true)
                .open(&to)?
                .set_modified(metadata.modified()?)?;
        }
    }
    Ok(())
}

/// Checks a staging directory a sandboxed install filled, before this process
/// follows anything in it: no link may lead out, the prefixes that get
/// promoted must be real directories, and Crux's own metadata names are free.
pub(crate) fn check_staging(staging: &Path) -> Result<(), String> {
    for name in ["installed.toml", ".installed.toml.tmp"] {
        match fs::remove_file(staging.join(name)) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => {
                return Err(format!("cannot remove staged '{name}': {err}"));
            }
            _ => {}
        }
    }
    for name in ["usr", "usr/local"] {
        if fs::symlink_metadata(staging.join(name)).is_ok_and(|m| m.is_symlink()) {
            return Err(format!("the package installed '{name}' as a symbolic link"));
        }
    }
    let root = fs::canonicalize(staging).map_err(|err| err.to_string())?;
    let mut pending = vec![root.clone()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir).map_err(|err| err.to_string())? {
            let entry = entry.map_err(|err| err.to_string())?;
            let kind = entry.file_type().map_err(|err| err.to_string())?;
            let path = entry.path();
            if kind.is_dir() {
                pending.push(path);
            } else if kind.is_symlink() {
                let target = fs::read_link(&path).map_err(|err| err.to_string())?;
                // A dangling link is judged by its text, which then must not
                // go up: `..` after another link means something else to the
                // kernel than to a lexical check.
                let inside = match fs::canonicalize(&path) {
                    Ok(resolved) => resolved.starts_with(&root),
                    Err(_) => {
                        target.is_relative()
                            && !target
                                .components()
                                .any(|c| c == std::path::Component::ParentDir)
                    }
                };
                if !inside {
                    return Err(format!(
                        "symlink '{}' points outside installation staging root: '{}'",
                        path.strip_prefix(&root).unwrap_or(&path).display(),
                        target.display()
                    ));
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temporary(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "crux_sandbox_{name}_{}",
            crate::core::filesystem::unique_temp_suffix()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "x").unwrap();
    }

    #[test]
    fn credentials_are_not_inherited() {
        for key in [
            "GITHUB_TOKEN",
            "SSH_AUTH_SOCK",
            "AWS_SECRET_ACCESS_KEY",
            "HOME",
            "LD_PRELOAD",
            "NIX_PATH",
        ] {
            assert!(!inherited(key), "{key}");
        }
        for key in [
            "PATH",
            "LC_ALL",
            "NIX_LDFLAGS",
            "NIX_CC_WRAPPER_TARGET_HOST_x",
        ] {
            assert!(inherited(key), "{key}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_tool_below_home_reveals_its_prefix_but_not_home() {
        let home = temporary("home");
        for file in [
            "tools/gcc/bin/gcc",
            "tools/gcc/lib/x.so",
            "tools/gcc/credentials",
            "bin/cmake",
            ".local/bin/meson",
            ".local/lib/python/x.py",
            ".local/share/keyrings/key",
            "compiler",
            "secret",
        ] {
            write(&home.join(file));
        }
        let mut policy = Policy::new(None);
        policy.home = Some(home.clone());
        for tool in [
            "tools/gcc/bin/gcc",
            "bin/cmake",
            ".local/bin/meson",
            "compiler",
        ] {
            policy.tool(&home.join(tool));
        }
        let visible = |file: &str| {
            let path = home.join(file);
            policy
                .confinement
                .read_only
                .iter()
                .any(|mount| path.starts_with(mount))
        };
        for file in [
            "tools/gcc/bin/gcc",
            "tools/gcc/lib/x.so",
            "bin/cmake",
            ".local/bin/meson",
            ".local/lib/python/x.py",
            "compiler",
        ] {
            assert!(visible(file), "{file}: {:?}", policy.confinement.read_only);
        }
        for file in [
            "secret",
            "tools/gcc/credentials",
            ".local/share/keyrings/key",
        ] {
            assert!(!visible(file), "{file}: {:?}", policy.confinement.read_only);
        }
        assert!(policy.writable(&home, &home).is_err());
        let _ = fs::remove_dir_all(home);
    }

    #[cfg(unix)]
    #[test]
    fn a_staged_link_that_leads_out_is_refused() {
        use std::os::unix::fs::symlink;
        let root = temporary("staging");
        let staging = root.join("staging");
        write(&staging.join("lib/libx.so.1"));
        symlink("libx.so.1", staging.join("lib/libx.so")).unwrap();
        write(&root.join("outside"));
        symlink(root.join("outside"), staging.join(".installed.toml.tmp")).unwrap();
        check_staging(&staging).unwrap();
        assert!(root.join("outside").is_file(), "only the link was removed");
        assert!(!staging.join(".installed.toml.tmp").exists());

        // Lexically inside, physically the parent of the staging directory.
        symlink(".", staging.join("s")).unwrap();
        symlink("s/s/..", staging.join("out")).unwrap();
        assert!(check_staging(&staging).is_err());
        fs::remove_file(staging.join("out")).unwrap();

        symlink(&root, staging.join("usr")).unwrap();
        assert!(check_staging(&staging).is_err());
        let _ = fs::remove_dir_all(root);
    }

    /// Build steps are stopped by killing the launcher, which must take every
    /// process inside the sandbox with it.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_timeout_stops_every_process_in_the_sandbox() {
        use std::time::Duration;
        let sandbox = Sandbox::default();
        let launcher = match sandbox.ensure_available() {
            Ok(launcher) => launcher,
            Err(reason) => {
                assert!(
                    std::env::var_os("CRUX_REQUIRE_SANDBOX_TESTS").is_none(),
                    "{reason}"
                );
                eprintln!("SKIPPED a_timeout_stops_every_process_in_the_sandbox: {reason}");
                return;
            }
        };
        let root = temporary("timeout");
        let mut policy = Policy::new(std::env::var_os("PATH"));
        policy.tool(Path::new("sh"));
        policy.tool(Path::new("sleep"));
        policy.writable(&root, &root).unwrap();
        let mut command = Command::new("sh");
        command.args([
            "-c",
            // `&&`: a killed `sleep` must not let its shell go on to write.
            "echo started > started; (sleep 2 && echo late > late) & sleep 30",
        ]);
        let mut confined = policy.wrap(launcher, &root, &command).unwrap();
        let output =
            crate::core::process::run_with_timeout(&mut confined, Duration::from_secs(1)).unwrap();
        assert!(output.timed_out);
        std::thread::sleep(Duration::from_secs(3));
        assert!(root.join("started").is_file());
        assert!(!root.join("late").exists(), "a process survived");
        let _ = fs::remove_dir_all(root);
    }
}
