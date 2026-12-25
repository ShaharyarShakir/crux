# Workspaces

A workspace is several Crux projects in one repository that share one dependency
resolution, one `crux.lock` and one `.crux` directory.

## Declaring a workspace

Add `[workspace]` to the `crux.toml` at the top of the repository:

```toml
[workspace]
members = ["apps/server", "libs/*"]
exclude = ["libs/experimental"]

[workspace.dependencies]
fmt = "^11"
util = { path = "libs/util" }
```

- `members` are paths relative to the root. A `*` is allowed only as a whole
  final component. It matches the directories below that point that contain a
  `crux.toml`; hidden directories are skipped. A directory named both directly
  and by a glob is one member.
- `exclude` lists paths, with no globs, that are never members. It also covers
  everything below them.
- A root without `[project]` or `[package]` is a *virtual root*: it may declare
  nothing but `[workspace]` tables. With either section, the root is a member
  too.
- Member paths may not be absolute, contain `..`, or lead outside the root
  through a symbolic link. Member names and directories must be unique, and a
  member cannot declare a workspace of its own.

## Inheriting dependencies

A member takes a dependency from `[workspace.dependencies]` like this:

```toml
[dependencies]
fmt = { workspace = true }
```

No other field may appear next to `workspace = true`. A relative `path` in
`[workspace.dependencies]` is relative to the root.

## Depending on another member

Use an ordinary [`path` source](direct-sources.md). The library needs a
`package.toml` and a CMake or Meson build, like any path package, and a
`crux.toml` with `[package]` to be a member:

```toml
# apps/server/crux.toml
[dependencies]
util = { path = "../../libs/util" }
```

A relative path is relative to the manifest that declares it. `crux.lock`
records it relative to the workspace root (`path+libs/util`), so the lockfile is
the same on every machine.

## One resolution

The dependencies of all members are resolved together, and only one version of a
package can exist. Incompatible requirements are an error that names the members:

```text
error: conflicting version requirements for package 'fmt':
  - client 0.1.0 requires ^10
  - server 0.1.0 requires ^11
```

Members that depend on the same package must also give the same source for it:
all from the registry, or all the same `git`, `url` or `path`.

## Running commands

Run commands at the root or in a member directory. Crux finds the root by
walking up from a directory that has a `crux.toml`. A project below the root
that is not a member behaves as a standalone project.

| Where you are | Default selection |
| --- | --- |
| A member directory, including a root that is a member | That member |
| A virtual root | All members for `check`, `lock`, `resolve`, `build` and `install` |

`-p <name>` (`--package`) selects a member by its package name, and
`--workspace` selects all of them.

```bash
crux build                 # at a virtual root: every member
crux build -p server
crux run -p server         # run needs exactly one member
crux add fmt -p server     # so do add and remove
crux lock --check
```

- `lock` and `lock --check` always cover the whole workspace.
- `resolve` for one member resolves everything, then lists what that member
  depends on.
- `build` and `install` for a member process only the packages it depends on.
  A shared dependency is built once. A `[package]` member's `build` builds what
  it depends on; the library itself is built when something depends on it.
- With several members, `build` skips `[project]` members whose language is
  `other`, and stops at the first failure.
- `add` and `remove` edit the member's `crux.toml` and the root `crux.lock`, and
  restore the manifest if the lockfile cannot be written. A `--path` is relative
  to the member's manifest.

## Where files go

| Contents | Location, from the root |
| --- | --- |
| Lockfile | `crux.lock` |
| Dependency builds and installations | `.crux/builds`, `.crux/installed` |
| Registry configuration | `.crux/config.toml` |
| Application build of the root member | `.crux/build` |
| Application build of another member | `.crux/members/<name>/build` |
| Everything for `--target` in another member | `.crux/members/<name>/targets/<target>` |
| `integrate cmake` at the root (all locked packages) | `.crux/cmake` |
| `integrate cmake` in another member (its packages) | `.crux/members/<name>/cmake` |

A `crux.lock` in a member directory is ignored with a warning. Crux never edits
or deletes it; remove it yourself once you no longer need it.

## Limitations

- `crux init` inside a member directory still writes a `crux.lock` there, which
  is then ignored.
- `crux import` keeps its `.crux/import.toml` in the project it imported.
- Ad-hoc runs (`crux run --bin`, `--sources`) ignore the workspace and use the
  current directory.
- Targets are declared per member, so members do not share dependency builds for
  a `--target`.
