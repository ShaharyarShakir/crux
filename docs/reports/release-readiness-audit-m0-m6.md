# Release-Readiness Audit: CMake and Meson Package Support

**Date:** 2026-11-29
**Audited state:** `main` at `8d07d80` (tag `v0.2.2`), clean working tree
**Scope:** audit only. This report is the only file added.
**Earlier audit:** [cmake-and-meson-release-readiness-audit.md](cmake-and-meson-release-readiness-audit.md) covered an uncommitted tree on 2026-11-28. This report re-checks it against the released commit and supersedes it.

Status labels:

- **Confirmed:** reproduced in this audit, or directly visible in code, repository or release state.
- **Risk:** found by inspection or inference, not reproduced.
- **Recommendation:** an improvement, not a defect.

"Blocks" means: blocks the **next** release (planned as v0.2.3).

## 1. Executive summary

**The release this audit was meant to gate has already happened.** `v0.2.2` was tagged and published on 2026-11-29 and contains CMake and Meson package support. Its CI run failed at tool installation, so formatting, Clippy, tests and the Meson tests never ran in CI for that commit. The release workflow published anyway.

Locally the commit is healthy: format, Clippy, check, 796 tests and 7 required Meson tests pass. The CMake golden fingerprint holds and `src/resolution` and `src/package` are unchanged since v0.2.1.

The tests do not cover several defects that reproduce on the released commit: a Meson package cannot consume a typical CMake `.pc` file, Crux-managed Meson options can be overridden, some diamond dependency graphs fail to link, and application builds keep stale `CFLAGS`. The v0.2.2 release notes and changelog entry do not mention Meson.

A local `act` run reproduced the CI failure. With the two version checks relaxed in a scratch copy, every CI step passed on one run and one unit test failed on another.

Since the earlier audit: the work is committed and the unpublished-v0.3.0 version claims are gone. The predicted CI failure happened, with a second failing check the earlier audit missed. The other build, registry and pkg-config findings are still present.

## 2. Verdict

**NOT READY.**

This applies to announcing Meson support as release quality and to cutting v0.2.3 from the current state. For CMake-only use nothing found here is a regression that calls for withdrawing v0.2.2.

| Severity | Count |
|---|---|
| Critical | 1 |
| High | 7 |
| Medium | 12 |
| Low | 10 |

## 3. Findings

### Critical

#### C1. CI is broken, and v0.2.2 was published without it (Confirmed, blocks)

- **Location:** `.github/workflows/ci.yml:82-83`, `test "$(ninja --version)" = "1.13.2"` and `test "$(pkg-config --version)" = "0.29.2"`; `.github/workflows/release.yml`.
- **Evidence:** CI run 46273359508 on `8d07d80` failed at "Install build tools". The runner image was `ubuntu-26.04`. `ninja --version` printed `1.13.2.git.kitware.jobserver-pipe-1`, so line 82 fails first; `pkg-config --version` printed `2.5.1`, so line 83 would fail next. Steps 1 to 6 were skipped. Reproduced locally with `act` (section 10). Release run 46273825001 succeeded five minutes later.
- **Why it matters:** no push or pull request that touches `tests/` can pass CI, and the published binary has no CI verification.
- **Action:** accept the Ninja version suffix, replace the exact `pkg-config` assertion with a minimum or a log line (fixing only one of the two leaves CI red), pin `runs-on` to a named Ubuntu release, and run the workflow with `act` before pushing.

### High

#### H1. v0.2.2 release documentation omits Meson and the API breaks (Confirmed, blocks)

- **Location:** `CHANGELOG.md` (`[Unreleased]` holds all Meson, dependency, caching and registry work; `[0.2.2]` lists three application-build items); `docs/releases/v0.2.2-release-notes.md` (no mention of Meson); `crux-site/src/content/docs/project/changelog.md`. The GitHub release body is only a compare link.
- **Also wrong in the v0.2.2 notes:** flags are said to be passed as `-DCMAKE_C_FLAGS=…`; they are emitted as `target_compile_options` / `target_link_options` (`src/build/generator.rs:320-355`). The application fingerprint is said to live under `.crux/builds/app/<profile>/<fingerprint>/`; the tree is `.crux/build/<profile>/` with a `crux-build.fingerprint` file (`src/build/app.rs:140-145`).
- **Why it matters:** users cannot learn that Meson exists, that packages rebuild once after upgrading, that `gcc`/`g++` are now passed to CMake, or that an invalid `CC` is now an error.
- **Action:** move the `[Unreleased]` entries under the release that shipped them, correct the notes, and add upgrade steps.

#### H2. CI runs tests only when files under `tests/` change (Confirmed, blocks)

- **Location:** `.github/workflows/ci.yml`, step "Detect test changes" and the `if:` on steps "Install build tools", "4" and "4b".
- **Why it matters:** a change to `src/`, `registry/`, `Cargo.lock` or `install/` merges with no test run and still shows green. `tests/official_registry.rs` is the guard for registry edits and is skipped for registry-only changes.
- **Action:** always run the test steps, or skip only for documentation and website paths.

#### H3. A Meson package cannot consume a typical CMake `.pc` file (Confirmed, blocks)

- **Location:** `src/build/package_dependencies.rs` (exports `PKG_CONFIG_PATH` as installed), `src/build/systems/meson.rs`; the test in `tests/meson_packages.rs` uses a hand-written relocatable `.pc`.
- **Reproduction:** a CMake `leaf` generating `leaf.pc` with `prefix=@CMAKE_INSTALL_PREFIX@`, consumed by a Meson `mid` through `dependency('leaf')`: `fatal error: leaf.h: No such file or directory`.
- **Why it matters:** this is the common way CMake projects write `.pc` files, so cross-build-system consumption often fails. A host copy under `/usr/local` could be picked up instead (Risk).
- **Action:** relocate `prefix` for Crux installations or pass `--define-prefix` in package builds, and test with a `configure_file` `.pc`.

#### H4. Crux-managed Meson options can be overridden (Confirmed, blocks)

- **Location:** `src/registry/metadata.rs:160-199`; `src/build/systems/meson.rs` (package options appended last).
- **Reproduction:** `--default-lib=shared` installed `liblib.so`; `--wrap-m=default` left `wrap_mode` at `default`, undoing `nodownload`; `-Dincludedir=elsewhere` installed headers in `elsewhere/`. All three builds exited 0. `-Dwrap_mode=default` is rejected only by Meson.
- **Why it matters:** `docs/reference/architecture.md:363` promises these are rejected. A definition can re-enable network wrap downloads.
- **Risk, by inspection:** `-Dpkg_config_path`, `-Dcmake_prefix_path`, `--cross-file` and `--native-file` are not rejected.
- **Action:** accept only `-Dname=value` in `meson_args` and reject managed names in that form. No published definition uses `meson_args`.

#### H5. Static link order is wrong for some diamond graphs (Confirmed, pre-existing, blocks unless listed as a known issue)

- **Location:** `src/build/dependency.rs:162-197`, `plan_app_dependencies`.
- **Reproduction:** `app → {aaa, bbb} → zed` (static), `aaa` using `zed`'s `z1` and `bbb` using `z2` from separate objects: ``undefined reference to `z2'``.
- **Why it matters:** depth-first preorder is not a topological order, and shared low-level libraries make this shape common.
- **Action:** order topologically, dependents first, and add the fixture.

#### H6. Application builds keep stale compiler flags (Confirmed, blocks)

- **Location:** `src/build/fingerprint.rs:222-278` (no `CFLAGS`/`CXXFLAGS`/`LDFLAGS`); `src/build/app.rs` (configure does not set or remove them). Package builds handle this in `src/build/selection.rs`.
- **Reproduction:** `CFLAGS=-DLEAK crux run` printed `LEAKED`; a following `crux run` without `CFLAGS` still printed `LEAKED`.
- **Why it matters:** the executable depends on an earlier shell environment, silently. It also contradicts the compiler and flag fingerprinting behaviour documented for packages.
- **Action:** reuse the package toolchain selection for applications and change the application fingerprint format so affected trees are discarded.

#### H7. One new-format registry definition breaks every older client (Confirmed; blocks registry publication, not a binary release)

- **Location:** `v0.2.1:src/registry/metadata.rs` (`deny_unknown_fields`); `src/registry/config.rs:18-24` (the official registry is `registry/` on this repository's default branch); `tests/official_registry.rs` (no guard against `schema_version` or `meson_args`).
- **Reproduction:** a v0.2.1 binary built from the tag, given one unrelated definition with `schema_version = 2`, failed `crux lock` with ``unknown field `schema_version` ``. The current client loaded it.
- **Why it matters:** merging to `main` publishes. v0.2.1 and earlier lose the whole registry, not just that package.
- **Current state:** safe. No official definition has `schema_version`, `meson_args` or `system = "meson"`.
- **Action:** add a guard test now. Before the first such definition, choose a transition (separate registry path or a stated deprecation window).

### Medium

| ID | Status | Location | Finding | Why it matters | Blocks | Action |
|---|---|---|---|---|---|---|
| M1 | Confirmed | `src/build/pkg_config.rs` (no `--static`; fallback reads only `Libs`) | A static library with `Libs.private: -lm` fails to link: ``undefined reference to `sin'`` | Static is the default; private link needs are common | No, if documented | Use `--static` for static libraries |
| M2 | Risk (inspection) | `src/build/pkg_config.rs` | The fallback does not follow `Requires`, is also used when `pkg-config` merely exits non-zero, and picks no module silently when several `.pc` files match none | Flags can vanish without a diagnostic; the changelog suggests otherwise | No, if documented | Warn on fallback and on no selection |
| M3 | Confirmed | `src/registry/git.rs`, `src/cli/commands/mod.rs` | With `good 1.1.0` at schema 3, `crux lock` selected 1.0.0 and said nothing | An older, possibly vulnerable version is chosen silently | No | Report skipped definitions during resolution |
| M4 | Confirmed | `src/registry/metadata.rs:26,98` | A missing `schema_version` means the newest schema. A typo or `schema_version = "3"` in one unrelated definition aborts the whole registry | Per-package isolation covers only newer integer versions; the default gets harder to change | No; decide early | Treat missing as 1; consider isolating parse errors |
| M5 | Confirmed | Public types, see section 4; `Cargo.toml` version | Source-breaking library changes shipped in a patch release | `^0.2.1` consumers receive breaks automatically if the crate is published to a registry | Yes, for notes | Document; use a minor bump for the next breaking change |
| M6 | Confirmed | See table below | Documentation is stale or contradictory | Users get wrong support and requirement information | Yes | Correct before tagging |
| M7 | Confirmed | `tests/meson_packages.rs`; `docs/reports/package-ecosystem-expansion.md` | No real upstream Meson project has been built; CMake evidence predates the pipeline changes | Fixtures did not expose H3 or H5 | Yes, for a Meson support claim | See section 9 |
| M8 | Confirmed | `tests/` | No end-to-end test for `meson_args`, `.pc` without `pkg-config`, diamond order, generated absolute-prefix `.pc`, or application flag invalidation | The High defects pass CI | No | Add with each fix |
| M9 | Risk | `Cargo.toml` `rust-version = "1.85.0"`; `README.md:53` | The code uses `let` chains, stable for edition 2024 from Rust 1.88 | The declared minimum probably cannot compile Crux | No | Verify, declare the true minimum, add a CI job |
| M10 | Confirmed | `.github/workflows/release.yml` | A `v*` tag publishes a non-draft release with no tests, CI check or tag/version match | Enabled C1 | Yes | Add checks or publish as draft |
| M11 | Risk | `release.yml:21`, `runs-on: ubuntu-latest` | The published binary was built on `ubuntu-26.04` | It may require a newer glibc than common distributions have; the asset was not downloaded or tested | No | Test on an older distribution; build on a pinned older image |
| M12 | Confirmed (failed once, passed once) | `src/core/process.rs:523`, `run_logged_streams_everything_to_the_log_and_bounds_memory` | Failed with "full stdout preserved in the log" in one `act` run and passed in the next with no code change. Likely cause (inspection): stdout and stderr readers write the log concurrently, so a stderr chunk can split the 2,000,000-byte run the test searches for | An intermittent red CI, and `cargo test` stops before the integration tests | Yes, once CI runs tests again | Assert on content in a way that tolerates interleaving |

**M6 detail**

| Location | Problem |
|---|---|
| `src/cli/args.rs:158` | `crux build` help says CMake only |
| `docs/reference/cli-reference.md:419` | Says non-CMake packages are rejected |
| `docs/reference/architecture.md:87` | Says the build engine is strictly CMake-only, contradicting line 362 |
| `crux-site/src/content/docs/registry/packages.md:17` | Catalog-only defined as "not CMake" |
| `README.md:53` | Flake tool list omits Meson and Ninja |
| `README.md:807` | Security note still names v0.2.1 |
| `docs/guides/installation.md` | No Meson, Ninja or pkg-config requirement |
| `docs/contributing/official-registry.md` | No Meson, `meson_args` or `schema_version` authoring rules |
| `docs/releases/release-checklist.md` | No Meson gates |
| `docs/releases/v0.3.0-release-notes.md` | Notes for a release that does not exist, duplicating v0.2.2 |

Ninja is correctly described as Meson's backend, not an adapter (`docs/reference/architecture.md:108,364`).

### Low

| ID | Status | Location | Finding and why it matters | Blocks | Action |
|---|---|---|---|---|---|
| L1 | Risk (inspection) | `src/build/systems/meson.rs` | Meson release builds do not set `b_ndebug`, so asserts stay on, unlike CMake Release | No | Decide and document |
| L2 | Recommendation | `src/build/systems/meson.rs` | Meson 1.10 / Ninja 1.13 floors are the oldest exercised, not proven requirements | No | Document; test older later |
| L3 | Confirmed | `src/build/toolchain.rs:395-405` | `CC="wrapper gcc"` fails for applications ("no compatible C compiler found") but is supported for packages | No | Fixed by H6's shared selection |
| L4 | Risk | `src/build/selection.rs` | `PKG_CONFIG_LIBDIR`, `PKG_CONFIG_SYSROOT_DIR`, `AR`, cross/native file contents are not fingerprinted | No | Document |
| L5 | Risk | `src/build/dependency.rs`, `pkg_config.rs` | Token-level de-duplication can break repeated `-isystem X` or `-include X` pairs | No | De-duplicate pairs |
| L6 | Risk (reproduced in the earlier audit, not repeated) | install current records, `integrate cmake` | After a path dependency stops building, integration can still use the last good install | No | Warn on source mismatch |
| L7 | Confirmed | `CMakeBuildEngine`, `CMakeInstallEngine`, `ToolchainInfo::cmake_version` | CMake-named API and messages also serve Meson | No | Defer renames |
| L8 | Confirmed | `ci.yml`, `release.yml`, `flake.nix` | CI does not use the Nix shell; CMake, GCC and Rust are unpinned; Cargo runs without `--locked` | No | Add `--locked` |
| L9 | Confirmed | `src/cli/commands/lock.rs` | `crux lock` needs a registry even with no dependencies | No | Skip loading when empty |
| L10 | Confirmed | `docs/reports/`, `docs/README.md` | No M5 (Meson adapter) report; `m6-registry-…` uses a milestone code against the naming rule. This report's requested filename does too | No | Rename later |

## 4. Public API compatibility

Compared textually between `v0.2.1` and `v0.2.2`. `cargo-semver-checks` was not run, and function signature changes were not exhaustively checked. No public type is `#[non_exhaustive]`. Whether the crate is published on crates.io was not checked.

| Type | Change | Effect |
|---|---|---|
| `AppDependency` | `compile_options`, `link_options` | Breaks struct literals and exhaustive destructuring |
| `AppCMakeConfig` | `build_settings`, `dependency_compile_options`, `dependency_link_options` | Breaks struct literals |
| `BuildConfiguration`, registry `BuildSection` | `meson_args` | Breaks literals without `..` |
| `BuildMetadata` | `build_system`, `selected_toolchain` | Breaks struct literals |
| `ToolchainInfo` | `build_system`, `build_tool_version`, `backend` | Breaks literals without `..` |
| `InstallRequest` | `source_checksum` | Breaks struct literals |
| `Manifest`, `ProjectConfig` | `build` | Breaks struct literals |
| `ColorEnv`, `Style`, UI config | new fields | Breaks struct literals |
| `BuildError` | Meson variants, `SanitizerUnsupported` | Breaks exhaustive matches |
| `InstallError` | Meson variants | Breaks exhaustive matches |
| `ManifestValidationError` | new variants, including `BuildSectionNotAllowed` | Breaks exhaustive matches |
| `SelectedToolchain`, `SelectedCompiler`, `BuildSettings`, `Sanitizer` | new | Additive |

`pkg_config`, `selection` and `systems` types appear in the source diff but sit in modules treated as internal; their external reachability was not verified with a compiler-based tool.

**Serialization:** new metadata fields are `Option` or have serde defaults, and `tests/m0_metadata_compat.rs` passes, so older metadata still loads. `AppDependency`, `AppCMakeConfig`, `InstallRequest` and the error enums are source-only changes. The lockfile format is unchanged. Registry TOML is not forward compatible (H7).

**Intent and communication:** the changes look intentional. The `[Unreleased]` changelog lists most Meson-related breaks; the released entry and notes list none.

**Smallest release strategy:** do not change the API. Add one "Breaking changes for library users (since v0.2.1)" list to the changelog, state that the CLI is the supported interface and the library API is unstable before 1.0, and use a minor version for any further break. v0.2.3 should then be fixes only; if it adds public fields or variants, call it v0.3.0 and delete the stale v0.3.0 notes first.

## 5. Registry compatibility

| Check | Result |
|---|---|
| Schema 1 definitions usable | Pass |
| Schema 2 supports Meson arguments | Pass; validation bypassable (H4) |
| Newer schema skipped per package | Pass for integer versions (reproduced) |
| One bad definition does not block others | Pass for newer schema only; fails for typo or string version (M4) |
| Diagnostics name package and cause | Parse errors name the file. Skipped schemas are not reported by `lock` (M3) |
| Unknown build system or invalid field fails safely | Pass: no CMake fallback (tests) |
| No premature official Meson packages | Pass: 18 `cmake`, 35 `catalog-only` |
| `libdrm` catalog-only | Pass |
| Old clients reading newer definitions | **Fail** (H7) |

## 6. Build correctness

**CMake packages:** golden fingerprint test passes; compiler selection, environment and recorded metadata come from one selection; dependency prefixes and pkg-config paths precede inherited values.

**CMake applications:** do not use that selection (H6, L3).

**Meson:** minimums agree across code, tests, docs and CI (1.10 / 1.13; CI pins 1.10.2 / 1.13.2, the flake gives 1.12.1 / 1.13.2). Arguments are argv-only and ordered. Static default, `libdir=lib`, `/usr/local` prefix and relocatable `.pc` are explicit but overridable (H4). The fingerprint covers tool versions, compilers, profile, library type, ordered arguments, environment and dependencies.

**Cross-system consumption:** Meson consuming CMake works with relocatable `.pc` (test) and fails with a generated absolute-prefix `.pc` (H3). CMake consuming Meson through `pkg_check_modules` was verified manually in the earlier audit, not repeated. Meson consuming a CMake config package without `.pc` is unverified.

**Shared pipeline:** the test suite covers failed builds leaving nothing reusable, rebuild of dependents, and header-only caching. These passed. Inter-process locking is absent (known limitation).

## 7. Pkg-config limitations

- Application queries use `--define-prefix`; package builds do not (H3).
- `Libs.private` and `Cflags.private` are not applied (M1).
- Without `pkg-config`, the fallback reads one file's `Cflags` and `Libs`, does not follow `Requires`, and warns only for requirements it cannot find (M2).
- Meson package builds need `pkg-config`; the fallback helps only application linking.
- No test runs with `pkg-config` absent.

## 8. CI and reproducibility

- C1 and H2 are the main problems.
- `CRUX_REQUIRE_MESON_TESTS=1` prevents silent Meson skips when step 4b runs; it has not run on the released commit.
- CMake tests have no skip guard found.
- `flake.nix` clears `NIX_CFLAGS_LINK` and explains why. It was left unchanged.
- The Nix shell provides every documented tool. `nix build` of the package was not run.
- Meson tests also passed with networking disabled (`unshare -rn`).

## 9. Real-world validation gaps

| Category | State |
|---|---|
| Upstream CMake packages recorded as built | 15 (`package-ecosystem-expansion.md`, 2026-11-19), before the shared pipeline changes |
| Upstream Meson packages built | **None** |
| Meson tests | Fixtures only; the `libdrm`-style fixture is not libdrm |
| Catalog-only | 35 definitions, including `libdrm 2.4.134` |

**Candidate:** `libdrm 2.4.134`. It has a URL and checksum, uses Meson, installs under `include/drm/` and ships several `.pc` files. It will likely need options to disable drivers, tests and man pages. Validate it as a local or scratch-registry package, never by editing the official registry (H7). Nothing was downloaded in this audit.

## 10. Test evidence

Environment: rustc 1.99.1, cargo 1.99.0, GCC 16.2.0, CMake 4.4.4, Meson 1.12.1, Ninja 1.13.2, pkg-config 0.29.2, `NIX_CFLAGS_LINK` empty, Linux x86_64.

| Command | Exit | Result |
|---|---|---|
| `nix develop --command cargo fmt --check` | 0 | no differences |
| `nix develop --command cargo clippy --all-targets -- -D warnings` | 0 | no warnings (after touching `src/lib.rs`'s timestamp to force a re-check) |
| `nix develop --command cargo check` | 0 | success |
| `nix develop --command cargo test` | 0 | 38 result groups, **796 passed, 0 failed, 0 ignored** |
| `CRUX_REQUIRE_MESON_TESTS=1 nix develop --command cargo test --test meson_packages` | 0 | **7 passed** |

The last command sets the variable outside `nix develop`, as requested; it is inherited by the shell.

**Reproductions** ran in a session scratch directory with a local fixture registry, isolated `CRUX_HOME` and cache, and `CRUX_OFFLINE=1`, using the debug build of `8d07d80` and a v0.2.1 build from `git archive`.

| Case | Outcome |
|---|---|
| Three Meson option spellings | overrides accepted (H4) |
| Meson consumes CMake absolute-prefix `.pc` | compile failure (H3) |
| Diamond graph | link failure (H5) |
| `Libs.private: -lm` | link failure (M1) |
| Application `CFLAGS` set, then unset | flag persists (H6) |
| Application `CC` with arguments | rejected (L3) |
| `lock`, no dependencies, missing registry | fails (L9) |
| v0.2.1 with `schema_version` in registry | whole registry fails (H7) |
| Newer schema, string version, typo | M3, M4 |

**Read-only external checks:** `git ls-remote`, `gh release list/view`, `gh run list/view`, GitHub releases API, and a header request for the install script (HTTP 200).

**Not run:** `cargo build --release`, `nix build`, `cargo package`, MSRV build, website build, published-binary test, upstream package builds.

### Local CI run with `act`

`act` 0.2.88 (from `nix run nixpkgs#act`), job `quality-and-tests`, image `catthehacker/ubuntu:act-26.04` plus `build-essential`, `cmake`, `git`, `curl` and `rustup`, which GitHub's hosted runner preinstalls and the `act` image lacks. This approximates the hosted runner; it is not identical (for example, steps run as root).

| Run | Workflow | Result |
|---|---|---|
| 1 | unmodified, stock `act` image | failed: `rustup: command not found` (image gap, not a Crux defect) |
| 2 | unmodified, extended image | failed at "Install build tools" with the same versions as GitHub (C1) |
| 3 | scratch copy: Ninja suffix accepted, `pkg-config` assertion removed | format, Clippy, check passed; unit tests 346 passed, 1 failed (M12); later steps not run |
| 4 | scratch copy: also `cargo test --no-fail-fast`, step 4b always run | **all steps passed**, including the release build; 803 tests passed (796 plus 7 required Meson), 0 failed |

The scratch copies lived outside the repository. `.github/workflows/ci.yml` is unchanged.

The working tree was clean before this report was added. Builds wrote only to ignored `target/` and the scratch directory.

## 11. Recommended fixes, in priority order

1. Fix both CI version assertions, pin the runner image (C1) and fix the flaky test (M12).
2. Run tests on all code and registry changes; gate the release workflow (H2, M10).
3. Correct the v0.2.2 changelog and release notes, including breaking changes (H1, M5).
4. Isolate application flags and compiler selection (H6, L3).
5. Relocate `.pc` prefixes for package builds (H3).
6. Restrict `meson_args` (H4).
7. Fix link ordering (H5).
8. Add the registry guard test and decide the old-client transition and schema default (H7, M4).
9. Handle `Libs.private`, fallback warnings and skipped-schema reporting (M1, M2, M3).
10. Build `libdrm` for real and re-verify the CMake tier (M7); add missing tests (M8).
11. Update documentation; verify the MSRV and binary portability (M6, M9, M11).

## 12. Release checklist

- [ ] Workflow passes locally with `act` before pushing
- [ ] CI green on the exact commit to be tagged, with test steps and the required Meson step executed
- [ ] Format, Clippy, check, tests and required Meson tests pass locally
- [ ] `cargo build --release`, `nix build`, `cargo package --list`
- [ ] MSRV build passes
- [ ] C1, H1, H2, H3, H4, H6 fixed; H5 fixed or listed as a known issue
- [ ] No `schema_version`, `meson_args` or `system = "meson"` under `registry/`, enforced by a test
- [ ] `libdrm` still `catalog-only`
- [ ] One real Meson package built in debug and release and linked into an application
- [ ] CMake verified tier rebuilt, results stored in the repository
- [ ] Upgrade from a v0.2.1 and a v0.2.2 project tried with existing `.crux/` and `crux.lock`
- [ ] Version consistent across `Cargo.toml`, `Cargo.lock`, `flake.nix`, installer, README and website
- [ ] Changelog, release notes and requirements published
- [ ] Published binary runs on the oldest supported distribution

## 13. Safe to defer

- Full pkg-config semantics in the fallback parser, if documented
- Per-package isolation of non-schema parse errors
- Publishing official Meson definitions, including `libdrm`
- Lower Meson and Ninja floors (L2), `b_ndebug` documentation aside (L1)
- Broader environment fingerprinting and option-pair de-duplication (L4, L5)
- Stale-install warning (L6), CMake-named types (L7), `#[non_exhaustive]`
- Nix-based CI (L8), offline lock (L9), report renames (L10)
- Inter-process locking, build timeouts, sandboxing
