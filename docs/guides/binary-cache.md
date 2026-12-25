# Binary Artifact Cache

Crux can install a dependency from a signed prebuilt archive instead of compiling it again, when the archive was built from identical inputs. Building from source is the default and is always the fallback. The cache is off until **you** configure both a cache location and a trusted key.

Linux with glibc only. On other systems everything is built from source.

## Trust model

A signature proves **who** built a binary. It does not prove that the binary is harmless, or that it was built from the source it names. Whoever holds a private key you trust can put arbitrary code into your application. Trust a key only if you would run whatever its holder runs, and remember that this includes anyone who steals the key, or who runs code on the machine that signs.

- Trusted keys and cache locations come only from your user-level `binary-cache.toml`. A project's `crux.toml`, its `.crux/` directory and `config.toml` cannot add either, so cloning a project cannot make Crux download its binaries.
- A signature covers the manifest, and the manifest covers the archive and every file in it. Nothing from an archive is extracted before the signature, size and SHA-256 are verified.
- A valid old entry stays valid. Whoever controls the cache can withhold entries or serve any entry you still trust, but only for exactly the inputs your build asks for.
- To revoke a key, remove it from `trusted_keys`. The next `crux build`, `crux run` or `crux install` rebuilds what that key supplied. Nothing is revoked until then.

## Publishing

```bash
crux cache keygen ~/keys/crux-signing          # writes the key (mode 0600) and crux-signing.pub
```

Configure the publishing machine to record its builds, in `~/.crux/binary-cache.toml` (`$CRUX_HOME/binary-cache.toml` if `CRUX_HOME` is set):

```toml
record_builds = true    # implied when 'caches' is set
```

Then build and push:

```bash
crux install                  # add --force to record packages installed earlier
crux cache push /srv/crux-cache --key ~/keys/crux-signing
crux cache verify /srv/crux-cache --trusted-key "$(cat ~/keys/crux-signing.pub)"
```

`push` writes only to a directory. Each entry is written aside and moved into place whole. An identical entry is left untouched; a different one for the same cache key is replaced. To publish over the network, upload the directory to any static HTTPS host. `push` skips local `path` packages (their contents can change) and installations that themselves came from a cache.

In a [workspace](workspaces.md), `push` uses the lockfile and installations at the workspace root. Run in a member's directory it exports what that member depends on; run at a virtual root it exports everything in the lockfile. The configuration file must be outside the whole workspace.

`push` refuses an installation that:

- was built without a record;
- contains the project, source or build directory in any file, or an absolute symlink. `.pc` prefixes that Crux already relocates are fine. Typical causes are debug information and `__FILE__` in debug builds, and `__FILE__` (for example through `assert`) in release builds;
- has hidden files the inventory does not list;
- was built for a named `--target`, with a toolchain file, with a `=native` flag, or on a system without glibc.

Keep the private key out of projects and backups you share. Crux never prints it.

## Using a cache

```toml
# ~/.crux/binary-cache.toml
caches = ["/srv/crux-cache", "https://cache.example.org/crux"]
trusted_keys = ["ed25519:<64 hex digits>"]
strict = false
```

| Key | Meaning |
|---|---|
| `caches` | Absolute directories or `https://` base URLs, tried in order |
| `trusted_keys` | Public keys, as written to `<key-file>.pub` |
| `strict` | A rejected entry is an error instead of a source build |
| `record_builds` | Record source builds so they can be pushed |

`crux build` and `crux install` then report where each package came from. `crux build <package>` compiles the named package itself and may take its dependencies from a cache. Sources are still downloaded and checksum-verified on a cache hit.

| Situation | Result |
|---|---|
| No entry, or cache unreachable | Source build (a warning for unreachable) |
| Bad signature, untrusted key, wrong identity, size or digest mismatch, unsafe archive | Warning with the reason, then source build |
| The same, with `strict` or `--strict-binary-cache` | Error |
| `--no-binary-cache` | Source build; installations from a cache are replaced |
| `--force` | Source build |

`crux run` has no switches of its own; it follows the configuration file.

## What has to match

An entry is used only when the cache key is equal. The key combines the package's build fingerprint (name, version, source digest, profile, build system and compiler versions, flags, dependencies, and whether the build was [sandboxed](build-sandboxing.md)) with what a fingerprint made for one machine leaves out: operating system, CPU architecture, C library, C++ standard library, compiler target triples and predefined macros, linker and assembler versions, and compiler-related environment variables such as `CPATH` and `NIX_CFLAGS_COMPILE`. A difference means a source build.

Limitations:

- Versions of system libraries that a package finds on the host (and that are not Crux dependencies) are **not** part of the key. Do not publish such packages to machines that may differ.
- Debug builds normally embed source or build paths, so they usually cannot be published.
- Inside `nix develop`, shared libraries can carry a RUNPATH pointing into the directory the shell was started from. It is harmless to linking but names a path on the publisher's machine.
- Empty directories of an installation are not preserved.

## Entry layout

```text
<cache>/v1/<package>/<version>/<cache-key>/
    manifest.toml     # identity, platform, archive size and digest, per-file digests, key id
    manifest.sig      # Ed25519 signature of the exact manifest bytes
    archive.tar.gz    # the installed files
```

The same installation produces the same bytes: no timestamps, host names, user names or absolute paths are written.

An installation taken from a cache has an extra table in `installed.toml` naming the signer and key:

```toml
[binary_cache]
key_id = "<32 hex digits>"
cache_key = "sha256:<64 hex digits>"
```
