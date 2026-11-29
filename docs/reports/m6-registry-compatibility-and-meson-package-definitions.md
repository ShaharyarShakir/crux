# M6 — Registry Compatibility and Meson Package Definitions

**Status:** implemented and verified inside the Nix development shell.  
**Date:** 2026-11-28  
**Branch:** `main` (no new branch or worktree created)  
**Base commit:** `7d7557649dba6a168212c03eb7628f29b27409d0`

## Objective

M6 closes the registry compatibility gap created by Meson package support, adds deterministic package-level Meson arguments, makes Meson CI coverage non-skipable, and resolves the outstanding M5 integration-review findings.

Four constraints guided the work:

1. Choose exactly one registry compatibility mechanism.
2. Fail an unsupported package individually without breaking the rest of the registry.
3. Keep package `meson_args` argv-only, ordered, validated, and fingerprinted without touching the CMake golden fingerprint.
4. Preserve the existing lockfile format and leave `libdrm` as catalog-only.

## Compatibility decision

The chosen mechanism is a **package-definition schema version**: `[package] schema_version`.

- `CURRENT_PACKAGE_DEFINITION_SCHEMA_VERSION = 2`.
- An omitted field means schema 2, so existing definitions keep loading.
- Schema 1 cannot declare `meson_args`.
- Schema 2 adds optional `[build] meson_args`.
- A definition declaring a newer version is skipped before strict TOML parsing. The package identity and reason are retained, the rest of the registry loads, and requesting that exact package through `build`, `install`, or `fetch` yields a package-specific “upgrade Crux or select an older version” diagnostic.

No minimum-client field, required-feature declaration, or other overlapping compatibility marker was added. No lockfile change was needed.

The static analysis review of M0–M5 found no dedicated M5 report in the tree; Meson M5 work was represented by source, tests, CI/Nix changes, and `CHANGELOG.md`. The concrete review findings addressed here are the stale Meson tool minimums in the skip message, unpinned CI tools, missing `Requires` handling in the `.pc` fallback, and incomplete architecture/catalog documentation.

## Implementation

### Registry schema and package-scoped failure

- `src/registry/metadata.rs`
  - Added `CURRENT_PACKAGE_DEFINITION_SCHEMA_VERSION`.
  - Added the optional `schema_version` field to the raw package section and a lightweight pre-parse reader for registry loading.
  - Added `BuildSection::meson_args`, validated as argv options with declared order preserved.
  - Rejected `cmake_args` with `system = "meson"`, `meson_args` with any other system, and `meson_args` with schema 1.
  - Centralized the Crux-managed Meson option list so registry validation and the Meson adapter cannot drift.
- `src/registry/git.rs`
  - `GitRegistry::open` pre-checks `schema_version` before `deny_unknown_fields` parsing.
  - Unsupported definitions are recorded in a deterministic `BTreeMap` and omitted from the catalog entries.
  - Added `GitRegistry::incompatibility`.
- `src/source/direct.rs`
  - Added `ActiveCatalog::incompatibility`, preferring direct definitions when present.
- `src/cli/commands/{mod,build,install,fetch}.rs`
  - Added `missing_definition_error`, which reports the recorded schema compatibility reason instead of a generic “not found” message when the exact package is requested.

### Meson package arguments and fingerprints

- `src/build/metadata.rs`: added `BuildConfiguration::meson_args` with a serde default.
- `src/cli/commands/mod.rs`: copies registry `meson_args` into the build configuration.
- `src/build/systems/meson.rs`
  - Validates every argument through the shared registry validator.
  - Appends arguments to `meson setup` after all Crux-managed options, preserving order and avoiding shell concatenation.
  - Rejects `--backend`, `--buildtype`, prefix/layout options, `--default-library`, `--wrap-mode`, and `-Dpkgconfig.relocatable` because Crux owns them.
- `src/build/fingerprint.rs`
  - `compute_meson` hashes each `meson_args` entry in order with a labelled length-prefixed field.
  - The CMake preimage remains byte-for-byte unchanged; a new test sets `meson_args` and still reproduces the M0 golden digest.

### pkg-config `Requires` diagnostics

- `src/build/pkg_config.rs`
  - Added structured `PkgConfigWarning::UnresolvedRequirement`.
  - The pure-Rust `.pc` fallback recognizes `Requires` and `Requires.private`, parses module names around version comparators, and warns when a module's `.pc` file is unavailable in the fallback search directories.
  - Simple `.pc` files keep their previous `Cflags`/`Libs` behavior.
- `src/build/dependency.rs`
  - Emits a structured warning naming the package, requirement field, and module, with guidance to make the `.pc` file discoverable.

### CI, skip diagnostics, and environment

- `tests/meson_packages.rs`
  - Corrected the skip message to Meson 1.10 and Ninja 1.13.
  - Added `CRUX_REQUIRE_MESON_TESTS=1`: when set, missing or outdated tools panic instead of skipping.
- `.github/workflows/ci.yml`
  - Installs Meson `1.10.2` and Ninja `1.13.2` in an isolated Python venv and apt-provided pkg-config.
  - Verifies the exact tool versions before running tests.
  - Adds a dedicated required Meson integration-test step with `CRUX_REQUIRE_MESON_TESTS=1`.
- `flake.nix`
  - Documented why `NIX_CFLAGS_LINK = "";` must remain: a non-empty value changed linker invocation enough to break sanitizer probes.
- `CHANGELOG.md`, `docs/reference/architecture.md`, `docs/guides/official-package-catalog.md`, and `docs/README.md` were updated.

The architecture docs now state that CMake and Meson are supported dependency build systems, the package lifecycle is shared, application builds remain CMake-specific, and Ninja is the Meson backend/executor rather than a Crux adapter.

## Source-compatibility notes

The following are additive at the data level but can break downstream exhaustive matches or full struct literals:

- `BuildError` and `InstallError` Meson variants.
- `AppDependency::{compile_options, link_options}`.
- `AppCMakeConfig::{dependency_compile_options, dependency_link_options}`.
- `BuildMetadata::build_system`.
- `ToolchainInfo::{build_system, build_tool_version, backend}`.
- `BuildConfiguration::meson_args` and registry `BuildSection::meson_args`.

These are called out explicitly in `CHANGELOG.md`. No installed-metadata or lockfile format changed.

## Verification

Tool versions reported by the Nix shell:

```text
$ nix develop --command sh -c 'meson --version; ninja --version; pkg-config --version; rustc --version; cargo --version'
1.12.1
1.13.2
0.29.2
rustc 1.99.1 (58cf8f9c3 2026-10-13) (built from a source tarball)
cargo 1.99.0 (5f94df478 2026-08-27)
```

Required checks:

| Command | Result |
|---|---|
| `nix develop --command cargo fmt --check` | passed |
| `nix develop --command cargo clippy --all-targets -- -D warnings` | passed, zero warnings |
| `nix develop --command cargo test` | **796 passed**, 0 failed, 0 ignored |
| `nix develop --command cargo check` | passed |

Additional checks:

- `nix develop --command cargo check --all-targets` passed.
- `CRUX_REQUIRE_MESON_TESTS=1 nix develop --command cargo test --test meson_packages` passed all 7 Meson integration tests.
- The M0 golden fingerprint tests passed, confirming CMake digests are unchanged.
- New/updated tests cover schema ordering and isolation, future-key tolerance, `meson_args` order, managed-option rejection, CMake fingerprint invariance, Meson fingerprint order sensitivity, and `Requires` warnings.

No network access was used during tests. No lockfile or official registry package definition was modified.

## Git state

- Feature branch: none; work remained on `main` as required by the no-branch/no-commit constraint.
- Worktree: repository root only.
- No commits, stages, pushes, pulls, merges, rebases, cherry-picks, resets, branch/worktree changes, or PR operations were performed.
- M0–M5 uncommitted work and untracked files were preserved.

M6-specific touched files:

- `.github/workflows/ci.yml`
- `CHANGELOG.md`
- `docs/README.md`
- `docs/guides/official-package-catalog.md`
- `docs/reference/architecture.md`
- `docs/reports/m6-registry-compatibility-and-meson-package-definitions.md` (new)
- `flake.nix`
- `src/build/dependency.rs`
- `src/build/fingerprint.rs`
- `src/build/metadata.rs`
- `src/build/pkg_config.rs` (untracked from M5, extended)
- `src/build/systems/meson.rs` (untracked from M5, extended)
- `src/cli/commands/build.rs`
- `src/cli/commands/fetch.rs`
- `src/cli/commands/install.rs`
- `src/cli/commands/mod.rs`
- `src/registry/git.rs`
- `src/registry/metadata.rs`
- `src/registry/mod.rs`
- `src/source/direct.rs`
- `tests/meson_packages.rs` (untracked from M5, extended)
- `tests/m0_build_commands.rs`
- `tests/m0_fingerprint_golden.rs`
- `tests/registry.rs`

## Known issues and limitations

- Clients released before schema 2 cannot read definitions that use `meson_args`; official registry adoption must wait for the release that supports this schema.
- The fallback parser emits diagnostics for unresolved transitive requirements but does not parse or append their flags. Real `pkg-config` remains the complete path.
- Resolution-only commands see a skipped future definition as an unavailable version. The schema-specific reason is surfaced when the exact package is requested by `build`, `install`, or `fetch`.
- No official Meson package was added. `registry/packages/libdrm/2.4.134/package.toml` remains catalog-only.
- Meson package builds continue to reset their build tree, and package builds have no timeout.
- Existing M1–M4 limitations (legacy installation records, inherited search-path content checks, and inter-process locking) remain characterized rather than fixed.

## Dependencies on other worktrees

None. M6 builds directly on the uncommitted M0–M5 work in this working tree. No other milestone branch was modified or assumed merged.

## Suggested handoff metadata

Conventional commit message:

```text
feat(registry): add schema-version compatibility and Meson package args
```

PR title:

```text
M6: Registry schema compatibility and deterministic Meson package arguments
```

PR description summary:

- Adds one package-definition schema mechanism with package-scoped diagnostics.
- Adds ordered, argv-only, fingerprinted `meson_args` with Crux-owned option protection.
- Emits structured warnings for unresolved pkg-config fallback requirements.
- Pins Meson/Ninja in CI and prevents Meson integration tests from silently skipping.
- Documents source-compatibility impacts, supported build systems, and the `NIX_CFLAGS_LINK` rationale.
- Preserves all lockfiles, installed metadata formats, CMake golden fingerprints, and the catalog-only status of `libdrm`.
