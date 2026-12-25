# Build Sandboxing

Dependency packages run their own CMake or Meson code on your machine. With the sandbox on, the configure, compile and install steps of a dependency cannot read your home directory, write outside their build and staging directories, or use the network.

The sandbox is **off by default**.

## Turning it on

For one command (`crux build`, `crux run`, `crux install` and `crux add`):

```bash
crux install --sandbox
crux build --no-sandbox
```

For a shell or a CI job:

```bash
export CRUX_SANDBOX=on      # also 1, true, yes; off, 0, false, no turn it off
```

For every project of a user, in `$CRUX_HOME/config.toml` (`~/.crux/config.toml`):

```toml
sandbox = "on"
```

Put the line above any `[registries.*]` table. Crux versions that predate the sandbox reject a configuration file that has this key.

The first of these that is set wins: the flag, then `CRUX_SANDBOX`, then the configuration.

A project's own `.crux/config.toml` may contain `sandbox = "on"`. It can only turn the sandbox on: `sandbox = "off"` there is ignored with a warning. Setting `CRUX_CONFIG_PATH` replaces both configuration files. In a [workspace](workspaces.md), the project's file is the one at the workspace root, and it applies to every member; a member's own `.crux/config.toml` is not read.

## It fails closed

If the sandbox is on and cannot start, Crux stops with an error. It never falls back to an unsandboxed build.

On Linux you need [bubblewrap](https://github.com/containers/bubblewrap) (`bwrap`) on `PATH` and unprivileged user namespaces:

```bash
sudo apt-get install bubblewrap   # Debian, Ubuntu
sudo dnf install bubblewrap       # Fedora
nix shell nixpkgs#bubblewrap      # Nix
```

If `bwrap` is installed but cannot start, check `/proc/sys/user/max_user_namespaces` and, on Ubuntu, `kernel.apparmor_restrict_unprivileged_userns`. An AppArmor profile that grants `userns` to `/usr/bin/bwrap` is narrower than turning that restriction off.

Windows and other platforms are unsupported: turning the sandbox on there is an error.

## What is sandboxed

| Step | Sandboxed |
|---|---|
| Dependency configure, compile and install (CMake and Meson) | Yes |
| Your application's own build | **No** |
| `[build] post_build` and `[run]` | **No** |
| Git, source downloads and extraction | No (Crux's own code; they need the network or your Git setup) |
| Compiler and toolchain detection by Crux | No (it runs the programs you chose) |

The application build is your code, so it is not confined. **It does read what dependencies installed**: their CMake configuration files run as part of your application's configure step, and their headers and libraries are compiled and linked into a program you then run. The sandbox limits what a dependency can do *while it is built*. It does not make a hostile dependency safe to use.

## What a sandboxed build can see (Linux)

Each step runs in new user, mount, PID, network, IPC, UTS and cgroup namespaces (`--unshare-all`), in a new terminal session, and is killed when Crux's process dies.

**Read-only:**

- The system directories that exist: `/usr`, `/bin`, `/sbin`, `/lib*`, `/nix/store`, `/run/current-system`, `/etc/alternatives`, `/etc/ld.so.cache`, `/etc/ld.so.conf*`. Nothing else of `/etc` or `/run`.
- The installations of the package's Crux dependencies.
- The tools Crux selected: CMake or Meson, Ninja, Make, pkg-config, the compilers and, for a target, `ar`, `ranlib` and the sysroot.
- What your own settings name: entries of `CMAKE_PREFIX_PATH` and `PKG_CONFIG_PATH`, and your toolchain file, the files it includes and the environment variables it reads.

**Writable:**

- The package's build directory.
- A private copy of the package source, shown at the source's own path. Some packages (zlib among them) write into their source tree. The copy keeps the shared source cache untouched.
- The staging directory, during install.

Everything else is absent or read-only. `/tmp` is a private, empty, writable directory, and `HOME` points at it. **A write to a path under `/tmp` may appear to succeed; it is discarded when the step ends.** A project that lives under `/tmp` or your home directory works, and only the paths above are visible.

There is no network, not even the host's loopback interface.

### Tools installed under your home directory

A compiler or tool below your home directory (`rustup`-style prefixes, `~/.local`, a Python virtual environment) is made visible by its installation prefix, limited to the usual subdirectories: `bin`, `lib`, `include`, `share` and similar. From `~/.local`, only program, library and CMake or Meson data directories are shown. The home directory itself is never exposed, and a source or build directory that would expose it is refused.

A program a build script looks up by itself, installed only under your home directory and not one of the selected tools, is not visible.

### Environment variables

The environment starts empty. A step receives what Crux sets for it, plus these if they are set:

- `PATH`, `LANG`, `LANGUAGE`, `LC_*`, `SOURCE_DATE_EPOCH`
- `CC`, `CXX`, `CFLAGS`, `CXXFLAGS`, `LDFLAGS`
- `CMAKE_PREFIX_PATH`, `CMAKE_INCLUDE_PATH`, `CMAKE_LIBRARY_PATH`, `CMAKE_TOOLCHAIN_FILE`, `PKG_CONFIG_PATH`
- The variables of the Nix compiler wrappers (`NIX_CC`, `NIX_CFLAGS_COMPILE`, `NIX_LDFLAGS` and related)

Variables your toolchain file reads are added. Credentials such as `GITHUB_TOKEN`, `SSH_AUTH_SOCK` or cloud keys are not passed. Other variables that affect compilers, such as `CPATH` or `LD_LIBRARY_PATH`, are also dropped.

## Caching

A sandboxed build never reuses a build tree or installation made without the sandbox, or the other way round: the mode and a policy version are part of a sandboxed package's fingerprint. Fingerprints of unsandboxed builds are unchanged. A sandboxed package also starts from a fresh build tree whenever it is rebuilt.

`crux install` still needs a working sandbox when everything is already cached.

The same separation holds for the [binary cache](binary-cache.md). With the sandbox on, only entries that were built with it are used, and everything else is built from source. That an entry was built in a sandbox is the signer's claim, like the rest of the entry. Restoring one runs none of the package's code.

## When a build fails

The error shows the CMake or Meson command and adds a note that network access and outside writes are blocked. Run with `-vv` to see the full output. Common causes:

- The build downloads something (`FetchContent`, `ExternalProject`, a Meson wrap).
- A flag or setting points at a directory the sandbox does not show.
- A package sets `CMAKE_C_COMPILER` or `CMAKE_CXX_COMPILER` in `cmake_args`, which is refused: Crux would have to run that program outside the sandbox.
- A package's own `-DCMAKE_TOOLCHAIN_FILE` includes files from outside the package.

Use `--no-sandbox` only for a package you trust.

## Limitations

The sandbox reduces what a build can reach. It is not a virtual machine.

- The build shares your kernel. A kernel vulnerability, or one in `bwrap`, can be used to escape.
- There is no system call filter, and nested user namespaces are not disabled.
- There are no limits on CPU time, memory, disk use or process count, and package build steps have no timeout.
- `/usr` (including `/usr/local`) and `/nix/store` are readable. Do not keep secrets there.
- Anything your own settings name (see above) is readable, so do not point `CMAKE_PREFIX_PATH` or a toolchain file at private data.
- File descriptors that Crux inherited without close-on-exec stay open in the build.
- A dependency's installed files are used by your unsandboxed application build and run.

### macOS

On macOS the steps run under `sandbox-exec` with a generated profile that denies by default, allows no network and allows writes only to the build and staging directories. **This has not been run on macOS**: only the generated profile text is unit-tested. There is no private source copy or private `/tmp` there, so a package that writes into its source tree fails to build. Apple marks `sandbox-exec` as deprecated.
