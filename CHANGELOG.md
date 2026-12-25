# Changelog

All notable changes to **Crux** will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

---

## [Unreleased]

### Added
- **Workspaces:** a root `crux.toml` with `[workspace]` groups several packages as `members` (a `*` is allowed as a whole path component; `exclude` removes paths). Members inherit versions with `dep = { workspace = true }` from `[workspace.dependencies]` and can depend on each other by path. The whole workspace is resolved once and locked in a single root `crux.lock`. A root without `[project]` or `[package]` is a virtual root. See [Workspaces](docs/guides/workspaces.md).
- `lock`, `resolve`, `build`, `install`, `integrate cmake`, `add`, `remove`, `run` and `fetch` work from the root or from a member directory. For one member, `build` and `install` process only the packages it depends on.

### Limitations
- `crux init` inside a member directory still writes a `crux.lock` there, which is ignored.
- Ad-hoc runs (`crux run --bin`, `--sources`) ignore the workspace.
- Targets are declared per member, so members do not share dependency builds for a `--target`.

---

## [0.2.4] - 2026-12-04

### Upgrading
- The first `crux build` or `crux run` after upgrading checks each dependency installation the project built earlier. An unchanged one is reused, and its sources must be available.
- Crux 0.2.3 and earlier reject a `crux.toml` that declares `[target.<name>]` tables.
- No public Rust API was added, removed or re-typed, and `crux.lock` is unchanged.
- Changing `CC`, `CXX`, `CFLAGS`, `CXXFLAGS`, `LDFLAGS`, `CMAKE_PREFIX_PATH`, `PKG_CONFIG_PATH` or the build tools now rebuilds the affected dependencies. Projects that use a CMake toolchain file get new fingerprints once.

### Added
- **Compilation targets:** `[target.<name>]` declares compilers, flags, sysroot and architecture for the application and every dependency, selected with `--target <name>` on `build`, `run`, `install` and `integrate cmake`. Each target keeps separate state under `.crux/targets/<name>/`, and a package definition cannot override its toolchain. Application settings and run commands are per target, and individual dependencies accept extra CMake options. See [Compilation Targets](docs/guides/target-configuration.md).
- `examples/riscv32-bare-metal`: a bare-metal RV32 program with a CMake dependency, built with Clang and lld 21 and run on QEMU in debug and release.
- Not yet supported: Meson packages and assembly sources in target builds. No cross GCC has been tested.

### Fixed
- `crux build` and `crux run` kept using installed dependencies after the compiler or flags changed; only the application was rebuilt.
- A CMake toolchain file was not part of any fingerprint, so a build made with one file was reused for another. Its contents, and files it includes by a literal, `${CMAKE_CURRENT_LIST_DIR}` or `$ENV{...}` path, are now covered. As in CMake, a relative include is looked up in the source directory.
- `crux integrate cmake --output <path>` wrote a wrong project root unless the file was two directories below it.

## [0.2.3] - 2026-12-01

### Upgrading
- Application build trees are rebuilt once.
- **Breaking:** `meson_args` accepts only `-Dname=value`. Rewrite other spellings (`--auto-features=disabled` becomes `-Dauto_features=disabled`). A definition with a rejected argument fails to load, and in a registry that stops the whole registry from loading. Options Crux manages are now also rejected in `-D` form, including subproject and `build.` forms: 0.2.2 accepted for example `-Dprefix`, `-Ddefault_library` and `-Dwrap_mode`. The managed names are `backend`, `buildtype`, `debug`, `optimization`, `prefix`, the install directories (`libdir`, `bindir`, `datadir`, `includedir`, `mandir`, `sysconfdir`, `localstatedir`, `sharedstatedir`), `default_library`, `wrap_mode`, `pkgconfig.relocatable`, `pkg_config_path` and `cmake_prefix_path`. No official registry definition uses `meson_args`.
- Crux 0.2.2 and earlier reject a `crux.toml` that uses `linker_script`, `post_build` or `[run]`.
- No public Rust API was added, removed or re-typed. `app_build_fingerprint` returns different values, and `Manifest::to_toml_string` does not write the three new keys (`crux add` and `crux remove` keep them).

### Security
- `[build] post_build` and `[run] command` execute programs chosen by the project, with your privileges and without a sandbox. Read `crux.toml` before running `crux build` or `crux run` on a project you did not write. Each command is printed before it runs, including with `--quiet`.

### Added
- **`[build] linker_script`** (GCC and Clang with a GNU-style linker): resolved against the project root, checked to be a regular file, and relinked when edited.
- **`[build] post_build`**: argument arrays run after a successful application build, without a shell, with the `{artifact}`, `{out_dir}` and `{profile}` placeholders and `CRUX_*` environment variables. A failing command fails the build.
- **`[run] command`**: an argument array that `crux run` executes instead of the application, with the same placeholders. Arguments after `--` are appended and the exit code is propagated.

### Fixed
- **Stale application flags**: `CFLAGS`, `CXXFLAGS` and `LDFLAGS` are part of the application fingerprint and are set or removed for every CMake invocation, so a flag from an earlier build is no longer reused.
- **Compiler commands for applications**: `CC="ccache gcc"` and the `CXX` equivalent work with `crux build`, `crux run`, `crux check` and `crux toolchain`. Applications now select compilers like packages do (`CC`/`CXX`, then `gcc`/`g++`, `cc`/`c++`, `clang`/`clang++`).
- **`.pc` files with a configure-time prefix**: package builds, Meson or CMake, could not find the headers of a CMake dependency whose `.pc` file says `prefix=/usr/local`. They now receive relocated copies; installed files are not changed.
- **Diamond dependency link order**: static libraries are now listed before everything they depend on.
- **Meson option protection**: long and abbreviated options and `-D` spellings could override the library type, wrap mode or install layout.
- **CI**: the Ninja and pkg-config version checks no longer fail on GitHub's runners, tests run for every change (not only changes under `tests/`), and publishing a release requires the CI workflow to pass on the released commit. A manual release run must now be started from the tag itself.
- An intermittently failing process-output test.
- Two `crux fetch` tests downloaded `fmt` from GitHub; they now use a local registry and a generated archive.

---

## [0.2.2] - 2026-11-29

*Corrected after publication: the Meson, dependency, caching and registry entries below shipped in v0.2.2 but were left under "Unreleased" and out of its release notes.*

### Added
- **`[build]` manifest table** with `c_flags`, `cxx_flags` and `linker_flags`, applied to the application only (never to dependencies) as individually quoted CMake arguments; no shell is involved.
- **Sanitizers**: `[build.sanitizers] address / undefined` for GCC and Clang, applied to compile and link, verified by a compile-and-link probe; unsupported toolchains produce a structured diagnostic instead of silently disabling the sanitizer.
- **Application build fingerprint** (compiler identity, flags in declared order, sanitizers, profile, CMake, dependencies); a differing or missing record discards the build tree.
- Unicode status glyphs and block progress bars on capable terminals; 256-color gray for secondary text. Redirected output remains plain ASCII.
- **Meson packages**: a package definition with `[build] system = "meson"` is built and installed with Meson and Ninja (Meson 1.10+, Ninja 1.13+), as static libraries by default and with `--wrap-mode=nodownload`. `cmake_args` cannot be used with it, and no official registry package uses it yet.
- The library enums `BuildError` and `InstallError` have new Meson variants.
- **Dependencies are visible to package builds**: a package is built with its direct and transitive Crux dependencies on `CMAKE_PREFIX_PATH`, `PKG_CONFIG_PATH` and `CMAKE_MODULE_PATH`.
- **pkg-config metadata consumption**: application builds query `.pc` files from requested Crux dependencies via `PKG_CONFIG_PATH` and apply their include directories, compile options, library directories, libraries and linker options to the application target. A pure-Rust `.pc` parser is used when pkg-config is unavailable, and configured prefixes are relocated to the Crux install directory. This resolves headers installed under a subdirectory such as `include/drm/` without package-specific flags.
- **Build-system-neutral metadata**: `ToolchainInfo` records `build_system`, `build_tool_version` and `backend` alongside the legacy `cmake_version` and `generator` fields, which remain unchanged for compatibility and fingerprints.
- Meson package builds are covered by C, C++, shared-library, `.pc`-driven include/flag, and cross-build-system dependency integration tests. The official package catalog keeps `libdrm` as `catalog-only` until a release with Meson support is published.
- **`meson_args`**: schema-2 package definitions may declare optional Meson options as an argv-only list. Order is preserved, Crux-managed options are rejected (incompletely; see 0.2.3), and the options are part of the Meson fingerprint without changing CMake fingerprints.
- **Registry compatibility policy**: the optional numeric `[package] schema_version` is the single compatibility mechanism. A definition from a newer schema is skipped with a package-specific diagnostic while unrelated packages remain available.
- The pure-Rust `.pc` fallback now reports unresolved `Requires` and `Requires.private` modules as structured diagnostics instead of silently omitting their flags.

### Fixed
- **Inherited search paths**: `CMAKE_PREFIX_PATH` and `PKG_CONFIG_PATH` are part of the package fingerprint when set, so packages built with them set are rebuilt once.
- **Dependents of a changed dependency**: dependency installations are part of the package fingerprint, and `crux build` / `crux run` rebuild every package that depends on a changed one. Installed packages with dependencies are processed once more after upgrading.
- **Stale dependency installations**: when several fingerprint directories existed, the first by name was used. Crux now records the current installation per package version and profile (`current-<profile>.toml`) and never chooses by name. A project with several installations and no record is reinstalled once by `crux build` / `crux run`.
- **Edited path dependencies**: `crux build` and `crux run` now rebuild and reinstall local path dependencies whose source changed.
- **Compiler selection for package builds**: `CC` and `CXX` are now resolved before fingerprinting and passed to CMake, so builds with different compilers no longer share a cache entry. Cache entries known to have used another compiler or unrecorded flags are rebuilt, and `crux install` replaces their installations.
- **`CFLAGS`, `CXXFLAGS`, `LDFLAGS`** are part of the package fingerprint when set.
- **Header-only packages** are no longer rebuilt on every invocation. A failed rebuild no longer leaves an earlier success record behind.
- Meson integration tests now report the actual minimums (Meson 1.10 and Ninja 1.13). CI installs pinned compatible tools and sets `CRUX_REQUIRE_MESON_TESTS=1`, so a missing or outdated tool fails instead of silently skipping the tests. (The CI version check itself failed on the release commit, so CI did not run these tests for 0.2.2; see 0.2.3.)
- Documented why `flake.nix` clears `NIX_CFLAGS_LINK`; do not remove it without reproducing the sanitizer-linker failure it prevents.

### Changed
- `crux build <package>` builds and installs the package's dependencies first, verifying them against `crux.lock`. A lockfile-only `crux build` installs packages that others depend on.
- The library type `InstallRequest` has a new public field, `source_checksum`.
- The library type `BuildMetadata` has a new public field, `selected_toolchain`.
- Package builds now pass `gcc`/`g++` to CMake explicitly instead of letting CMake pick `cc`/`c++`. An invalid `CC`, `CXX` or compiler override is an error.
- **Source compatibility for downstream Rust code**: recent Meson and dependency-visibility work is additive at the data level but can break exhaustive matches and struct literals. `BuildError` and `InstallError` have new Meson variants; `ToolchainInfo` has new public fields `build_system`, `build_tool_version` and `backend`; `BuildMetadata` has `build_system`; `AppDependency` has `compile_options` and `link_options`; `AppCMakeConfig` has `dependency_compile_options` and `dependency_link_options`; `BuildConfiguration` and registry `BuildSection` have `meson_args`. Downstream exhaustive matches on the enums and full struct literals for these types must be updated. No lockfile or installed-metadata format changed.

---

## [0.2.1] - 2026-11-20

### Security
- **Direct/path source tree symlink escape (HIGH)**: hardened direct Git and local-path source-tree validation so symlinks resolving outside the validated source root are rejected before hashing, copying, or building.
- **HTTPS-only archive enforcement (MEDIUM)**: remote source archives must use HTTPS; unencrypted `http://` archive URLs are rejected.
- **Registry Git `rev` validation (MEDIUM)**: invalid registry and direct-source Git `rev` values are validated before subprocess execution, producing an actionable error instead of a panic.

### Fixed
- **CLI/documentation mismatch (HIGH)**: `crux integrate cmake --output <path>` is now accepted by the CLI. The default output remains `.crux/cmake/CruxDependencies.cmake`, and both CLI references include an example.
- Corrected the documented extraction ceiling from 500 MB to 1 GB uncompressed and removed the inaccurate constant-time digest comparison claim; SHA-256 digests are compared after normalization.
- Fixed stale "M19 application build engine" labels in current docs and repaired website footer anchors to point at real architecture headings.

### Documentation
- Added direct-source coverage to the security model and site security page, including Git argv-only execution with null stdin and timeouts, immutable commit resolution, SHA-256 verification before extraction, real deterministic tree digests, HTTPS-only archives, and conflict/cycle checks.
- Aligned `ROADMAP.md`, the release checklist, the M24 report (with a v0.2.1 amendment), and documentation indexes. v0.2.0 remains tagged/published; v0.2.1 is the forward hotfix. Users of untrusted direct sources should upgrade.

---

## [0.2.0] - 2026-11-20

### Added
- **Project Configuration & Toolchain Detection**:
  - Standardized C, C++, and `other` project initialization with `--language` and `--standard` options.
  - Project-aware compiler detection with explicit `CC`/`CXX` overrides and actionable diagnostics.
- **Application Build & Execution**:
  - `crux build` compiles local C/C++ applications using internal deterministic CMake generation under `.crux/build/generated/`.
  - Isolated Debug and Release application build and runtime trees, `crux run` argument forwarding, stdin passthrough, environment inheritance, and nonzero exit propagation.
  - Recursive source discovery with deterministic ordering, mixed-language rejection, and symlink confinement.
- **Dependency Management**:
  - `crux add` and `crux remove` update `crux.toml` and `crux.lock` transactionally with manifest rollback on failure.
  - Lock preferences are preserved, Debug dependencies are installed automatically, and local applications link installed packages through generated CMake.
- **Official Package Ecosystem**:
  - 50 curated package identities and 53 concrete versions, including a verified CMake-buildable tier and five reference applications.
  - Offline catalog consistency tests and a dedicated package catalog guide.
- **Existing Project Import**:
  - `crux import` performs conservative read-only discovery of C/C++ sources, CMake and Makefile layouts, include roots, and multiple executable candidates.
  - Writes a minimal manifest plus Crux-managed `.crux/import.toml`; preserves user build files and never overwrites an existing manifest.
- **Direct Package Sources**:
  - Git (`--git` with `--tag`, `--branch`, `--rev`, or `--commit`), SHA-256-verified remote archive (`--url` + `--sha256`), and local directory (`--path`) dependencies.
  - Direct sources are normalized into the existing resolver, lockfile, acquisition, build, install, and CMake integration pipeline.
  - Git refs resolve to immutable commits, locked commits are never silently upgraded, and `crux lock --update` is the explicit refresh path.
  - Deterministic source-tree digests, source conflict/cycle detection, path rebasing, moved-workspace support, and safe Git argv execution.
- **Documentation & Release Engineering**:
  - Direct-source and project-import guides, expanded CLI/architecture/security references, and v0.2.0 release notes and checklist.
  - 515 automated unit and integration tests, including offline Git, archive, direct-source, import, application, and E2E CLI coverage.

### Changed
- Version metadata in `Cargo.toml`, `Cargo.lock`, `flake.nix`, installer defaults, release workflow examples, documentation, and website badges updated to v0.2.0.
- `.gitignore` uses the anchored `/build/` rule, keeping `src/build/` Rust sources tracked.

### Security
- Git URLs and refs are validated and passed without shell interpretation; Git subprocesses use null stdin and hard timeouts.
- Remote archives require SHA-256 verification before extraction; existing Zip Slip, symlink escape, and decompression-bomb protections remain enforced.
- Direct Git and local sources receive real deterministic source-tree hashes. No OS-level build sandbox is present in v0.2.0; see the security model.

---

## [0.1.0] - 2026-11-15

### Added
- **Project Initialization & Manifest Validation**:
  - `crux init` command for scaffolding `crux.toml` manifests with strict name validation.
  - `crux check` command validating package name, version, and dependency constraints.
- **Strict Semantic Versioning & Resolution Engine**:
  - SemVer 2.0.0 compliance via `semver` crate with support for caret (`^`), tilde (`~`), wildcard (`*`), and comparison ranges (`>=`, `<`).
  - Deterministic backtracking dependency resolver enforcing C/C++ One Definition Rule (ODR) collision prevention (at most one version of any package in the resolved dependency graph).
  - Breadth-first search cycle detection.
  - `crux resolve` command for previewing the resolved dependency graph without touching disk state.
- **Deterministic Lockfiles**:
  - `crux.lock` TOML format (version 1) with byte-for-byte canonical reproducibility and SHA-256 digests.
  - `crux lock` command for generating, synchronizing, and checking (`--check`, `--update`) lockfiles.
- **Git Package Registries**:
  - `crux registry` CLI (`add`, `list`, `update`) for cloning and managing local and remote Git registries.
  - Initial seed registry supporting `fmt` (11.0.2, 11.1.1), `zlib` (1.3.0, 1.3.1), and `catch2` (3.7.1, 3.8.0).
- **Source Acquisition & Security**:
  - Streaming HTTPS downloads using `ureq` with TLS certificate validation.
  - SHA-256 integrity verification before cache persistence or extraction; automatic deletion of corrupt payloads.
  - Safe extraction engine for `.zip`, `.tar`, and `.tar.gz` with defense-in-depth against Zip Slip path traversal and decompression bombs (500 MB max size, 50k files, 100:1 compression ratio).
  - Content-addressed archive and source caches (`~/.crux/cache`).
  - `crux fetch` command.
- **CMake Build Engine**:
  - Out-of-source CMake compilation (`.crux/builds/<pkg>/<version>/<fingerprint>/`).
  - Deterministic `BuildFingerprint` generation incorporating package identity, build profile, source checksum, and compiler toolchain detection.
  - Build diagnostics and stdout/stderr capture in dedicated log files.
  - `crux build` command.
- **Staged Package Installation**:
  - Atomic two-stage installation engine: staging directory verification followed by atomic directory publication to `.crux/installed/<pkg>/<version>/<fingerprint>/`.
  - Symlink escape detection and classification of installed files into `installed.toml` inventory.
  - `crux install` command supporting `--locked` and `--force` flags.
- **CMake Consumer Integration**:
  - Relocatable `.crux/cmake/CruxDependencies.cmake` generator with safe path escaping and variable sanitization.
  - Automatic `CMAKE_PREFIX_PATH` configuration enabling standard `find_package(<Pkg> CONFIG REQUIRED)`.
  - `crux integrate cmake` command.
- **Distribution & Developer Tooling**:
  - Reproducible `flake.nix` providing development shell and `packages.default` for Nix builds.
  - GitHub Actions CI workflow (`.github/workflows/ci.yml`), release workflow (`.github/workflows/release.yml`), and documentation deployment (`.github/workflows/website.yml`).
  - One-line curl/sh installer script (`install/install.sh`).
  - Complete documentation suite: Installation, Quickstart, CLI Reference, Security Threat Model, Architecture, and Release Checklist.
