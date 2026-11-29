# CMake and Meson Release-Readiness Audit (M0–M6)

**Date:** 2026-11-28
**Audited state:** `main` at `7d75576` (same commit as `origin/main`) plus the uncommitted and untracked changes in the working tree
**Scope:** audit only. This report is the only file added to the repository.
**Filename:** the request named `release-readiness-audit-m0-m6.md`. The repository's naming rule forbids milestone codes in filenames, so the descriptive name is used instead.

Each finding is labelled:

- **Confirmed**: reproduced during this audit, or directly provable from the code or repository state.
- **Risk**: found by inspection or inference, not reproduced.
- **Recommendation**: an improvement, not a defect.

## 1. Executive summary

The shared package pipeline and the basic CMake and Meson paths work: formatting, Clippy, check, all 796 tests and the 7 required Meson tests pass, the CMake golden fingerprint is unchanged, and the lockfile code is untouched since v0.2.1.

Crux is still not releasable with Meson support from its current state:

- Meson support exists only in the working tree. It is not committed.
- The README, website and installer on `main` say v0.3.0 is released. No v0.3.0 tag or GitHub release exists, so the default install command targets a missing release.
- The uncommitted CI change asserts a `pkg-config` version that the runner will not have.
- End-to-end reproductions found build defects the test suite does not cover: Crux-managed Meson options can be overridden, a Meson package cannot consume a typical CMake `.pc` file, and some diamond dependency graphs fail to link.
- No real upstream Meson project has been built.

## 2. Verdict

**NOT READY.**

| Severity | Count |
|---|---|
| Critical | 2 |
| High | 5 |
| Medium | 10 |
| Low | 8 |

The blockers are bounded. Once C1, C2 and H1–H5 are addressed and one real Meson package has been built, "ready with conditions" is a realistic next verdict.

Releases already exist (v0.1.0, v0.2.0, v0.2.1), so this would be the first release **with Meson support**, not the first release of Crux.

## 3. Findings

### Critical

#### C1. Meson support is not committed (Confirmed, blocks release)

- **Location:** `src/build/systems/meson.rs`, `src/build/pkg_config.rs`, `tests/meson_packages.rs` (all untracked); about 30 modified tracked files, including `.github/workflows/ci.yml`, `flake.nix`, `src/registry/*` and `CHANGELOG.md`.
- **Why it matters:** `origin/main` equals local `HEAD` and contains none of the Meson adapter or registry schema work. A tag cut now ships no Meson support. The tracked changes reference the untracked modules, so a partial commit would not compile. The `docs/reports/` renames also appear as 18 deletions plus untracked replacements; committing only the tracked side would delete reports and break links.
- **Action:** the owner reviews and commits the work, including the untracked files, on a branch, and lets CI run on it before merging (see H1).

#### C2. v0.3.0 is advertised as released but does not exist (Confirmed, blocks release)

- **Location:** `README.md:5`; `crux-site/src/pages/index.astro:20,109,112`; `install/install.sh:16` (`DEFAULT_VERSION="v0.3.0"`); `ROADMAP.md` M26 row ("released in v0.3.0"); `CHANGELOG.md` `[0.3.0] - 2026-11-24`; `Cargo.toml` and `flake.nix` (`0.3.0`).
- **Evidence:** `gh release list` shows v0.2.1 as latest. `git ls-remote --tags origin` has no v0.3.0.
- **Why it matters:** the website's `curl … main/install/install.sh | bash` command defaults to a release that is not there, so new installs fail today. The new work would also report the same version number as the unpublished 0.3.0.
- **Action:** decide the version line before anything else. Recommended: release the current work as **v0.4.0**. Either publish v0.3.0 from its intended pre-M0 commit, or record it as never published and fold its notes into 0.4.0. Until one release exists, point the installer default back to v0.2.1.

### High

#### H1. The new CI step will fail on `ubuntu-latest` (Risk with strong evidence, blocks release)

- **Location:** `.github/workflows/ci.yml`, step "Install build tools": `test "$(pkg-config --version)" = "0.29.2"`.
- **Why it matters:** `ubuntu-latest` moved to Ubuntu 26.04 during October and November 2026 ([runner-images issue 14748](https://github.com/actions/runner-images/issues/14748)). Since 24.04, Ubuntu's `pkg-config` package has been a [transitional package for pkgconf](https://packages.ubuntu.com/en/noble/pkg-config), which reports a 1.x or 2.x version. 0.29.2 is what the local Nix shell reports. This step has never run: it is uncommitted, and the last successful CI runs predate it. The failure was not observed directly.
- **Action:** assert a minimum or only record the `pkg-config` version, and pin `runs-on` to a specific Ubuntu release. Run it on a branch.

#### H2. A Meson package cannot consume a typical CMake `.pc` file (Confirmed, blocks release)

- **Location:** `src/build/package_dependencies.rs:179-209` (exports `PKG_CONFIG_PATH` as installed); `src/build/systems/meson.rs`; `tests/meson_packages.rs:421` uses a hand-written relocatable `.pc`.
- **Reproduction:** a CMake package generating `leaf.pc` with `prefix=@CMAKE_INSTALL_PREFIX@` installs `prefix=/usr/local`. A dependent Meson package using `dependency('leaf')` fails with `fatal error: leaf.h: No such file or directory`.
- **Why it matters:** this is the common way CMake projects write `.pc` files. If the host has the library under `/usr/local`, the build could silently use the host copy instead (Risk, not reproduced). Applications are unaffected on this path because Crux queries with `--define-prefix`. The limitation is noted briefly in `docs/reference/architecture.md`.
- **Action:** relocate `prefix` to a `${pcfiledir}`-relative value for Crux installations (or have package builds invoke pkg-config with `--define-prefix`), and add a test using a `configure_file`-generated `.pc`. If deferred, state clearly that CMake-to-Meson consumption needs relocatable `.pc` files.

#### H3. Crux-managed Meson options can be overridden (Confirmed, blocks release)

- **Location:** `src/registry/metadata.rs`, `CRUX_MANAGED_MESON_OPTIONS` and `validate_meson_arg`; applied in `src/build/systems/meson.rs:132-136`.
- **Reproduction** (path packages with `meson_args`, Meson 1.12.1):

| Argument | Result |
|---|---|
| `--default-lib=shared` | accepted; a shared library was installed |
| `--wrap-m=default` | accepted; effective `wrap_mode` became `default`, undoing `nodownload` |
| `-Dincludedir=elsewhere` | accepted; headers installed under `elsewhere/` |
| `-Dprefix=…`, `-Dbuildtype=…`, `-Ddefault_library=…`, `-Dwrap_mode=…` | rejected only by Meson ("Pick one"), not by Crux |
| `--pref=/opt/x` | rejected by Meson as ambiguous |

- **Why it matters:** validation matches exact `--name` spellings, while Meson also accepts abbreviated long options and the `-Dname=` form. The documented guarantee ("Options owned by Crux … are rejected") is false, and a definition can re-enable wrap downloads.
- **Also by inspection (Risk):** `-Dpkg_config_path`, `-Dcmake_prefix_path`, `--cross-file` and `--native-file` are not rejected.
- **Action:** allow only the `-Dname=value` form in `meson_args` and reject managed names in that form. No published definition uses `meson_args`, so tightening now breaks nobody. Add tests for each row above.

#### H4. Static link order is wrong for some diamond graphs (Confirmed, pre-existing since v0.2.1, should block)

- **Location:** `src/build/dependency.rs:159-195`, `plan_app_dependencies`.
- **Reproduction:** `app → {aaa, bbb}`, both depending on static `zed`; `aaa` needs `z1`, `bbb` needs `z2`, in separate object files. Order is `aaa, zed, bbb`, and the link fails with ``undefined reference to `z2'``.
- **Why it matters:** a depth-first preorder is not a topological order. Shared low-level libraries (zlib, for example) make this shape ordinary. It is not an M0–M6 regression.
- **Action:** order dependencies topologically (dependents first) and add this fixture as a test. If deferred, list it as a known issue.

#### H5. One new-format definition in the official registry would break every released client (Confirmed; blocks registry publication, not the binary release)

- **Location:** `v0.2.1:src/registry/metadata.rs` (`deny_unknown_fields`) and `v0.2.1:src/registry/git.rs` (errors propagate); `src/registry/config.rs:18-24` (the official registry is `registry/` on this repository's default branch).
- **Reproduction:** a v0.2.1 binary built from `git archive` was given a registry with one unrelated definition containing `schema_version = 2`. `crux lock` for a different package failed with ``unknown field `schema_version` ``. The current client loads the same registry.
- **Why it matters:** merging to `main` publishes. `schema_version` on a CMake package, or `meson_args`, stops all older clients, not only users of that package. Per-package isolation protects only clients from this release onward. `tests/official_registry.rs:178-182` rejects `system = "meson"` today but does not reject `schema_version`.
- **Current state:** no official definition has `schema_version`, `meson_args` or `system = "meson"`, and `libdrm` is `catalog-only`.
- **Action:** add a test forbidding `schema_version` and `meson_args` under `registry/`. Plan how old clients will be handled (a separate registry subdirectory or branch, or a long deprecation window) before the first such definition. "Wait until the release is published" (current wording in `docs/guides/official-package-catalog.md`) does not protect users who have not upgraded.

### Medium

#### M1. `Libs.private` is dropped when linking applications (Confirmed, does not block if documented)

- **Location:** `src/build/pkg_config.rs:172-211` (no `--static`), and the fallback parser at `:309-343` (reads only `Libs` and `Cflags`).
- **Reproduction:** a static library whose hand-written `.pc` has `Libs.private: -lm` fails to link with ``undefined reference to `sin'``. A Meson-generated `.pc` for a static library lists `-lm` in `Libs` and links correctly.
- **Why it matters:** static is the Crux default. Autotools-style, CMake-templated and hand-written `.pc` files often use private fields.
- **Action:** use `--static` when the selected library is static. Otherwise document it.

#### M2. The `.pc` fallback and module selection omit flags silently (Confirmed by inspection, does not block if documented)

- **Location:** `src/build/pkg_config.rs:375-388` (a resolved `Requires` produces no flags and no warning), `:153-169` (silent fallback when `pkg-config` exits non-zero, not only when it is absent), `:108-143` (one module per package; with several `.pc` files and no name match, none is used and nothing is reported).
- **Why it matters:** the warning appears only when a required file is missing, so the more common case is silent. `CHANGELOG.md` can be read as saying nothing is omitted silently. No end-to-end test runs without `pkg-config`.
- **Action:** warn whenever the fallback is used and whenever no module is selected; document that the fallback does not follow `Requires`.

#### M3. A skipped newer-schema definition is invisible to `lock` (Confirmed, does not block)

- **Location:** `src/registry/git.rs` (skip at load); `src/cli/commands/mod.rs`, `missing_definition_error` (used only by `build`, `install`, `fetch`).
- **Reproduction:** with only a schema 3 version, `crux lock` says `package 'future' not found in catalog`. With 1.0.0 and a schema 3 1.1.0, it locks 1.0.0 without any notice.
- **Why it matters:** the normal first command is `lock` or `add`, so the upgrade advice is rarely seen, and a silent older selection can miss a security fix. The M6 report acknowledges part of this.
- **Action:** print the recorded incompatibilities during resolution.

#### M4. Schema defaulting and error isolation have sharp edges (Confirmed, decide before release)

- **Location:** `src/registry/metadata.rs` (`default = current_package_definition_schema_version`), `src/registry/git.rs`.
- **Behaviour:** an omitted `schema_version` means the newest schema (2), so a definition with `meson_args` and no version loads here and breaks old clients. At schema 3, the meaning of every unversioned definition changes. A single typo (`licence`) or `schema_version = "3"` still aborts the whole registry.
- **Why it matters:** the default is hard to change after release.
- **Action:** make an omitted field mean schema 1, so `meson_args` requires an explicit `schema_version = 2`. Per-package isolation of other parse errors can wait.

#### M5. Public API breaks are only partly documented (Confirmed, blocks release notes)

- **Location:** `CHANGELOG.md`; see section 4.
- **Why it matters:** because v0.3.0 was never published, downstream code moving from v0.2.1 also gets the 0.3.0 breaks, which the `[0.3.0]` entry lists as additions only.
- **Action:** one "Breaking changes for library users" list relative to v0.2.1.

#### M6. Documentation is stale or contradictory (Confirmed, blocks release)

| Location | Problem |
|---|---|
| `src/cli/args.rs:28,158` | `build` help says CMake only |
| `docs/reference/cli-reference.md:419` | says non-CMake packages are rejected, contradicting line 352 |
| `crux-site/src/content/docs/reference/cli.md:192`, `registry/packages.md:17` | CMake-only claims |
| `crux-site` changelog and roadmap | no Meson content |
| `README.md:53` | flake tool list omits Meson and Ninja; no Meson/Ninja requirement stated |
| `README.md:807`, `docs/guides/installation.md:4,106` | still say v0.2.1 |
| `docs/guides/installation.md` | no Meson 1.10+, Ninja 1.13+ or pkg-config requirement |
| `docs/releases/release-checklist.md` | targets v0.3.0; no Meson gates; build step says CMake |
| `docs/contributing/official-registry.md` | no Meson, `meson_args` or `schema_version` authoring rules |
| `docs/reference/architecture.md:87` | says build and install paths reject non-CMake definitions |
| Package authoring | no user-facing guide to writing a Meson `package.toml` |

- **Correct today:** Ninja is described as Meson's backend, not as an adapter (`docs/reference/architecture.md:364`).
- **Action:** fix before tagging, and add 0.4.0 release notes with upgrade and migration steps (one-time rebuilds, `gcc`/`g++` now passed to CMake, invalid `CC` is now an error).

#### M7. No real-world Meson validation, and CMake evidence is old (Confirmed gap, blocks release)

- **Location:** `tests/meson_packages.rs`, `docs/reports/package-ecosystem-expansion.md`. See section 9.
- **Action:** build at least one real Meson package, and re-run the 15-package CMake matrix on the new pipeline, recording the results in the repository.

#### M8. Important behaviours have no integration test (Confirmed gap, does not block by itself)

- **Missing:** `meson_args` reaching `meson setup` end to end; a CMake package consuming a Meson package (works, verified manually); a Meson package consuming a CMake config package without `.pc`; Meson header-only caching (works, verified manually); a run without `pkg-config`; diamond link order.
- **Location:** `tests/`.
- **Action:** add tests together with the H2–H4 fixes.

#### M9. The release workflow publishes without verification (Confirmed, recommended before release)

- **Location:** `.github/workflows/release.yml`.
- **Why it matters:** a `v*` tag builds and publishes a non-draft release with no tests, no check that CI passed, and no check that the tag matches `Cargo.toml`.
- **Action:** add the version check and test step, or publish as draft.

#### M10. The declared MSRV is wrong (Risk, pre-existing, should be fixed in this release)

- **Location:** `Cargo.toml:5` (`rust-version = "1.85.0"`), `README.md:53`, `docs/guides/installation.md`.
- **Why it matters:** the code uses `let` chains (13 matching lines; 11 already in v0.2.1), stabilised for edition 2024 in Rust 1.88. Rust 1.85 should fail to compile it. No 1.85 toolchain was available to confirm, and CI does not test the MSRV.
- **Action:** declare 1.88 or later and add an MSRV job.

### Low

| ID | Status | Location | Finding and why it matters | Blocks | Action |
|---|---|---|---|---|---|
| L1 | Confirmed | `src/build/systems/meson.rs:117-130` | Meson release builds keep `b_ndebug=false`, so asserts stay enabled, unlike CMake `Release`. Same profile, different behaviour. | No | Decide and document, or set `-Db_ndebug=true` for release (change before first release to avoid a fingerprint format change later). |
| L2 | Recommendation | `src/build/systems/meson.rs:19-21` | Floors of Meson 1.10 and Ninja 1.13 are "oldest exercised", not known requirements, and exclude many distribution toolchains. | No | Document prominently; test older versions later. |
| L3 | Confirmed | `docs/reports/`, `docs/README.md` | There is no M5 (Meson adapter) report. The M6 report is named `m6-…`, against the repository's naming rule, and is linked from the docs index. | No | Rename it; accept or fill the M5 gap. |
| L4 | Risk | `src/build/selection.rs`, `fingerprint.rs` | `PKG_CONFIG`, `PKG_CONFIG_LIBDIR`, `PKG_CONFIG_SYSROOT_DIR`, `AR`, `CC_LD` and cross/native file contents are not fingerprinted, so stale cache hits are possible. | No | Document; extend later. |
| L5 | Risk | `src/build/dependency.rs:118-127`, `pkg_config.rs:254-292` | Options are de-duplicated token by token, which can corrupt repeated `-isystem X` or `-include X` pairs. | No | Treat option and argument as one unit. |
| L6 | Confirmed | install current records, `crux integrate cmake` | After a path dependency is edited so it no longer builds, `integrate cmake --profile debug` still succeeds with the last good installation. The failed build leaves no success record, but the previous install stays current. | No | Document, or warn when the source checksum differs. |
| L7 | Confirmed | `CMakeBuildEngine`, `CMakeInstallEngine`, `ToolchainInfo::cmake_version`, `InstallError::EmptyInstallation` | CMake-named types, fields and messages also serve Meson; the empty-install message blames CMake rules for a Meson package. | No | Fix the message now; defer renames. |
| L8 | Confirmed | `.github/workflows/ci.yml`, `flake.nix` | CI does not use the Nix shell: CI pins Meson 1.10.2 while the flake gives 1.12.1; CMake, GCC and Rust are unpinned; Cargo runs without `--locked`. | No | Add `--locked`; consider a Nix CI job. |

## 4. Public API compatibility

Compared textually against the last published release (v0.2.1) and the pre-M0 commit `92ef981`. `cargo-semver-checks` was not run, and signature changes to free functions were not exhaustively checked. No public type is marked `#[non_exhaustive]`.

### Source-breaking since the pre-M0 baseline

| Type | Change | Breaks |
|---|---|---|
| `AppDependency` | `compile_options`, `link_options` | struct literals, exhaustive destructuring |
| `AppCMakeConfig` | `dependency_compile_options`, `dependency_link_options` | struct literals |
| `BuildConfiguration`, `BuildSection` | `meson_args` | literals without `..` |
| `BuildMetadata` | `build_system`, `selected_toolchain` | struct literals |
| `ToolchainInfo` | `build_system`, `build_tool_version`, `backend` (now also `Default`) | literals without `..` (the repository's own tests needed edits) |
| `InstallRequest` | `source_checksum` | struct literals |
| `BuildError` | `MissingMesonBuild`, `MissingMeson`, `MesonFailed` | exhaustive matches |
| `InstallError` | `MissingMesonConfig`, `MesonInstallFailed` | exhaustive matches |

### Additional breaks relative to v0.2.1 (from the unpublished 0.3.0 work)

New fields on `AppCMakeConfig` (`build_settings`), `Manifest`, `ProjectConfig`, `ColorEnv`, `Style` and `UiConfig`; new variants `BuildError::SanitizerUnsupported` and two `ManifestValidationError` variants.

### Additive only

`SelectedCompiler`, `SelectedToolchain`, `CURRENT_PACKAGE_DEFINITION_SCHEMA_VERSION`, `GitRegistry::incompatibility`, `ActiveCatalog::incompatibility`, `CMakeBuildEngine::with_environment`, `InstallRequest::with_source_checksum`, and private field changes in the engines. `PkgConfigMetadata` and `PkgConfigWarning` sit in a crate-private module and are not public API. No new build-system enum is public (`BuildSystemKind` is crate-private).

### Serialization

- New `BuildMetadata`, `BuildConfiguration` and `ToolchainInfo` fields have serde defaults (or are `Option`), so older metadata still deserializes. `tests/m0_metadata_compat.rs` passes.
- `ToolchainInfo.cmake_version` and `generator` gained `#[serde(default)]`, which loosens parsing: a missing value now becomes an empty string instead of an error.
- `InstallRequest`, the error enums, `AppDependency` and `AppCMakeConfig` are not serialized; their changes are source-only.
- Registry TOML is not forward compatible with older clients (H5).
- `src/resolution/` has no diff against v0.2.1, so the lockfile format is unchanged.

### Intent and documentation

The changes look intentional. The `[Unreleased]` changelog covers the M0–M6 breaks reasonably well (spread over three bullets) but not the 0.3.0 ones.

### Smallest reasonable release strategy

1. Publish as **0.4.0**; in 0.x, a minor bump is how a breaking change is signalled.
2. Put one consolidated breaking-change list, relative to v0.2.1, in the changelog and release notes.
3. State that the supported interface is the CLI and the library API is unstable before 1.0.
4. Do not redesign the API for this release. `#[non_exhaustive]` and engine renames can be considered later.

## 5. Registry compatibility

| Check | Result |
|---|---|
| Schema 1 definitions remain usable | Pass. All official definitions are unversioned and load; explicit schema 1 is accepted and rejects `meson_args`. |
| Schema 2 supports Meson arguments | Pass, order preserved (unit tests). Validation is bypassable (H3). |
| Newer schemas skipped per package | Pass for integer versions (reproduced). |
| One incompatible package does not block others | Pass for newer schema. Fails for any other parse error or a non-integer version (M4). |
| Diagnostics name package and cause | Pass for `build`, `install`, `fetch`; not for `lock` or `add` (M3). |
| Unknown build systems and invalid fields fail safely | Pass. No fallback to CMake; invalid fields abort loading. |
| No premature official Meson packages | Pass. |
| `libdrm` catalog-only | Pass. |
| Old clients reading newer definitions | **Fail by design of the old clients** (H5). A definition that only changes `system` to `"meson"`, with no new keys, parses on old clients and is rejected as catalog-only (inspection). |

## 6. CMake and Meson build correctness

### CMake

- The golden fingerprint expectation is unmodified (the test diff only adds new input fields) and passes.
- `CC`/`CXX` resolution, argument passing and environment application come from one `ToolchainSelection`, used for fingerprint, command and metadata.
- Dependency prefixes and `PKG_CONFIG_PATH` are placed ahead of fingerprinted inherited values.
- Intentional behaviour changes: `gcc`/`g++` passed explicitly; one-time rebuilds after upgrade.
- Application builds now set `PKG_CONFIG_PATH` and apply `.pc` options (H4, M1, M2, L5 apply).

### Meson

- Minimums are consistent: code, test skip message and docs say 1.10/1.13; CI pins 1.10.2/1.13.2; the flake provides 1.12.1/1.13.2.
- Arguments are argv-only and ordered. Managed options are not reliably protected (H3).
- The fingerprint covers Meson and Ninja versions, compilers and targets, profile, library type, ordered `meson_args`, environment and dependencies, in a separate labelled format.
- Prefix `/usr/local`, `libdir=lib`, static default and relocatable `.pc` generation are set explicitly, subject to H3. `NDEBUG` differs (L1).
- `CPPFLAGS`, `DESTDIR` and `NINJA` are removed from setup, compile and install.

### Cross-system consumption

| Direction | Result |
|---|---|
| Meson → CMake dependency with relocatable `.pc` | Works (test) |
| Meson → CMake dependency with generated absolute-prefix `.pc` | **Fails** (H2) |
| CMake → Meson dependency via `pkg_check_modules` | Works (manual) |
| Meson → CMake config package without `.pc` | Not verified |

Meson packages install no CMake config files, so CMake consumers of `crux integrate cmake` must use pkg-config for them rather than `find_package` (inspection; document it).

### Shared pipeline

- Build metadata is removed before a rebuild and written only after success.
- A stale-compiler rebuild writes a reinstall marker first.
- Installation publishes from staging, drops the old current record before publishing, and records dependency installations.
- Header-only caching works for CMake (tests) and Meson (manual).
- Editing a leaf source rebuilds its dependent (test).
- Inter-process locking is absent (a known limitation recorded in the M6 report).
- The public `BuildEngine` and `InstallEngine` traits handle only CMake packages without Crux dependencies, as documented.

## 7. Pkg-config limitations

- Variable expansion is limited to `${var}` and `pcfiledir`, up to 10 passes.
- The fallback rebinds only a `prefix` of exactly `/usr` or `/usr/local`.
- The fallback reads `Cflags` and `Libs` of one file. It ignores `Libs.private` and `Cflags.private`, and does not follow `Requires` or `Requires.private` (M1, M2).
- Its structured warning covers only requirements whose file cannot be found.
- Relocation with `--define-prefix` applies to application queries, not package builds (H2).
- Meson itself needs `pkg-config` for these dependencies; the fallback helps only application linking.

## 8. CI and reproducibility

- Meson tests cannot silently skip in the new step (`CRUX_REQUIRE_MESON_TESTS=1`). The earlier plain `cargo test` step may skip, but the required step follows it.
- One Meson test (the missing-`meson.build` case) has no availability guard; the other six use it.
- CMake tests have no skip guard found, so a missing CMake fails them.
- H1 (the pkg-config assertion) and L8 (CI differs from Nix) apply.
- `flake.nix` clears `NIX_CFLAGS_LINK` with an explanation. In this audit's shell the ambient value was `-L/usr/lib -L/usr/lib32`, it was empty inside `nix develop`, and the sanitizer tests passed. No workaround was altered.
- The flake provides the documented toolchain, including Meson, Ninja and pkg-config. The packaged `nix build` output was not built or checked.

## 9. Real-world validation gaps

| Category | State |
|---|---|
| Upstream CMake packages recorded as built | 15, per `package-ecosystem-expansion.md` dated 2026-11-19: benchmark, cJSON, CLI11, catch2, cxxopts, doctest, fmt, googletest, nlohmann-json, pcre2, spdlog, tomlplusplus, yaml-cpp, yyjson, zlib |
| Currency of that evidence | Predates the M0–M6 pipeline changes; cited logs were under `/tmp` and are not in the repository |
| Older retained versions (`fmt 11.0.2`, `zlib 1.3.0`, `catch2 3.7.1`) | No current build evidence seen |
| Upstream Meson packages built | **None** |
| Meson test coverage | Local fixtures only, including `libdrm-pilot`, which imitates libdrm's layout and is not libdrm |
| Catalog-only | All other official entries, including `libdrm 2.4.134` |

No upstream source was downloaded or built in this audit.

**Candidate:** `libdrm 2.4.134`. It already has a catalog entry with a URL and checksum, uses Meson, installs headers under `include/drm/`, and has several `.pc` files, which exercises module selection. It will likely need options to disable drivers, tests and man pages, and may need system dependencies. Validate it from a local path package or scratch registry, not by editing the official registry (H5). It is untested.

## 10. Test evidence

Environment inside `nix develop`: rustc 1.99.1, cargo 1.99.0, CMake 4.4.4, Meson 1.12.1, Ninja 1.13.2, pkg-config 0.29.2, GCC 16.2.0, Linux x86_64. All Cargo commands ran with `CARGO_NET_OFFLINE=true`.

| Command | Exit | Result |
|---|---|---|
| `nix develop --command cargo fmt --check` | 0 | no differences |
| `nix develop --command cargo clippy --all-targets -- -D warnings` | 0 | no warnings (incremental cache) |
| `nix develop --command cargo check` | 0 | success |
| `nix develop --command cargo test --no-fail-fast` | 0 | 38 test result groups, **796 passed, 0 failed, 0 ignored** |
| `CRUX_REQUIRE_MESON_TESTS=1 nix develop --command cargo test --test meson_packages` | 0 | **7 passed**, 0 failed |

`--no-fail-fast` was added to the requested test command so one failure could not hide others.

Not run: CI, `cargo build --release`, `nix build`, `cargo package`, MSRV build, website build, network-dependent upstream builds.

### Additional reproductions

Run in a session scratch directory with isolated `CRUX_HOME`, `XDG_CACHE_HOME` and `CRUX_OFFLINE=1`, using the working-tree debug binary and a v0.2.1 binary built from `git archive`. These fixtures were temporary; the findings above describe each one well enough to turn into tests.

| Case | Outcome |
|---|---|
| Meson static library with system `-lm` | links |
| Hand-written `.pc` with `Libs.private: -lm` | link failure (M1) |
| Diamond graph, distinct objects | link failure (H4) |
| Meson option spellings | bypasses (H3) |
| CMake consumes Meson package | works |
| Meson consumes CMake absolute-prefix `.pc` | compile failure (H2) |
| Meson header-only, second run | package not recompiled |
| v0.2.1 with `schema_version` in registry | whole registry fails (H5) |
| Newer schema, typo, string version | M3, M4 |

Read-only external checks: `gh release list`, `gh run list`, `git ls-remote`, and web searches about runner and package versions.

The working tree's status, tracked diff and untracked file contents were identical before and after the build, test and reproduction runs, before this report was added. Cargo wrote to the ignored `target/` directory.

## 11. Recommended fixes, by priority

1. Decide the version line; fix the installer default and the "v0.3.0 released" claims (C2).
2. Commit the working tree on a branch, including untracked files (C1).
3. Fix the CI pkg-config assertion and get a green run (H1).
4. Restrict `meson_args` to safe `-D` options (H3).
5. Fix dependency link ordering (H4).
6. Relocate `.pc` prefixes for package builds, or document the limitation (H2).
7. Add the official registry guard test and plan the old-client transition (H5).
8. Settle the schema default and `NDEBUG` behaviour while they are still free to change (M4, L1).
9. Handle or document `Libs.private` and fallback omissions (M1, M2).
10. Surface incompatibilities during `lock` (M3).
11. Correct the MSRV (M10) and harden the release workflow (M9).
12. Build one real Meson package and re-verify the CMake tier (M7); add the missing tests (M8).
13. Update documentation, API notes and release notes (M5, M6).

## 12. Release checklist

- [ ] Version chosen and set in `Cargo.toml`, `Cargo.lock`, `flake.nix`, installer, README, website, roadmap
- [ ] All intended files committed, including untracked modules, tests and renamed reports; tree clean
- [ ] CI green on the release commit, with the required Meson step executed
- [ ] `fmt`, `clippy -D warnings`, `check --all-targets`, `test`, required Meson tests
- [ ] MSRV build passes
- [ ] `cargo build --release`, `nix build`, `cargo package --list`
- [ ] H1–H4 fixed or, for H2 and H4, explicitly listed as known issues
- [ ] Registry guard test present; no `schema_version`, `meson_args` or `system = "meson"` under `registry/`
- [ ] `libdrm` still `catalog-only`
- [ ] One real Meson package built in debug and release and consumed by an application
- [ ] 15-package CMake tier re-verified, results recorded in the repository
- [ ] Upgrade from a v0.2.1 project tried once (existing `.crux/` and `crux.lock`)
- [ ] Changelog, release notes, breaking-change list, limitations and requirements published
- [ ] Tag matches the crate version; after publishing, the website install command works on a clean machine

## 13. Safe to defer until after release

- Full pkg-config semantics in the fallback parser (document first)
- Per-package isolation of non-schema registry parse errors
- Publishing official Meson package definitions, including `libdrm` (do not rush; see H5)
- Lower Meson and Ninja minimums (L2)
- Broader environment fingerprinting (L4) and option-pair de-duplication (L5)
- A warning for stale last-good installations (L6)
- Renaming CMake-named types and fields (L7), `#[non_exhaustive]`
- Nix-based CI (L8)
- Inter-process locking, build timeouts, sandboxing
- Writing the missing M5 report (L3)
