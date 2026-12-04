---
title: Compilation Targets
description: Build an application and all its dependencies for another system with [target.<name>] and --target.
---

A target describes the compiler and ABI settings of something other than a normal build for this machine, such as bare-metal firmware. The application **and every dependency** are built with them.

```bash
crux build --target firmware
```

Without `--target`, Crux builds for this machine and ignores all `[target.*]` tables.

## Declaring a target

Targets go in the application's `crux.toml`. Angle brackets are placeholders: Crux assumes no architecture and adds no flags of its own.

```toml
[target.firmware]
triple    = "<triple>"
system    = "none"                 # bare metal; or "linux"
processor = "<processor>"
c         = ["<triple>-gcc"]
cxx       = ["ccache", "<triple>-g++"]
c_flags      = ["<cpu and ABI flags>", "-ffreestanding"]
cxx_flags    = ["<cpu and ABI flags>", "-ffreestanding"]
linker_flags = ["<cpu and ABI flags>", "-nostdlib"]

[target.firmware.packages.mathlib]  # CMake options for one dependency
cmake_args = ["-DMATHLIB_BUILD_TESTS=OFF"]

[target.firmware.build]             # the application only
cxx_flags     = ["-Wall"]
linker_script = "linker/firmware.ld"

[target.firmware.run]
command = ["sh", "scripts/emulate.sh", "{artifact}"]
```

| Key | Required | Meaning |
|---|---|---|
| `triple` | yes | Compiler target triple |
| `system` | yes | `"linux"` or `"none"` |
| `processor` | yes | `CMAKE_SYSTEM_PROCESSOR` |
| `c`, `cxx` | both | Compiler and fixed arguments, one array entry each; no shell is involved |
| `ar`, `ranlib` | no | Default: what the C compiler reports with `-print-prog-name` |
| `sysroot` | no | Directory, relative to the project or absolute |
| `c_flags`, `cxx_flags`, `linker_flags` | no | For the application and all dependencies |

Each flag is one word: no whitespace, quotes, backslashes, `$` or `;`. `--target` and `--sysroot` are rejected in flags; use the `triple` and `sysroot` keys.

With GCC, `<compiler> -dumpmachine` must equal `triple` exactly. Clang is given `--target=<triple>`.

## What applies to what

| Setting | Application | Dependencies |
|---|---|---|
| `[target.X]` | yes | all of them |
| `[build]`, `[run]` | host builds only | never |
| `[target.X.build]`, `[target.X.run]` | target X only | never |
| `[target.X.packages.<pkg>]` | no | that package only |

`[target.X.build]` **replaces** `[build]`. A target inherits no host flags, sanitizers, linker script, post-build or run command; repeat what you want to keep. It accepts the same keys as `[build]`.

Package overrides accept only `-DNAME=value`. They cannot set compilers, flags, the system, sysroot, search paths or the install layout. A package definition that sets a toolchain variable such as `CMAKE_C_FLAGS`, or passes `--toolchain`, `--preset` or `-C`, fails the target build.

## Environment

A target build takes its compilers and flags from the manifest only. `CC`, `CXX`, `ASM`, `CFLAGS`, `CXXFLAGS`, `ASMFLAGS`, `CPPFLAGS`, `LDFLAGS`, `CPATH`, `C_INCLUDE_PATH`, `CPLUS_INCLUDE_PATH`, `LIBRARY_PATH`, `CMAKE_TOOLCHAIN_FILE`, `CMAKE_PREFIX_PATH`, `CMAKE_INCLUDE_PATH`, `CMAKE_LIBRARY_PATH`, `CMAKE_PROGRAM_PATH`, `PKG_CONFIG_PATH`, `PKG_CONFIG_LIBDIR` and `PKG_CONFIG_SYSROOT_DIR` are removed, and Crux says which of them were set. `PATH` is still used.

With `system = "none"` or a `sysroot`, headers, libraries, CMake packages and pkg-config modules of this machine are hidden. Only dependencies and the sysroot are searched.

## Commands

`--target <name>` works with `build`, `run`, `install` and `integrate cmake`.

- `crux run` uses `[target.X.run] command`. Without one, the program is run directly only when `system = "linux"` and `processor` is this machine's architecture; otherwise it is built and `run` reports an error.
- `post_build` and `run` commands accept `{target}` and see `CRUX_TARGET`.
- `crux integrate cmake --target X` writes `.crux/targets/X/cmake/CruxDependencies.cmake`. The consuming CMake project has to use a matching toolchain of its own.
- `lock`, `resolve` and `fetch` do not depend on the target. One `crux.lock` serves all targets.

## State and rebuilding

Each target has its own builds, installations and application tree under `.crux/targets/<name>/`. The host's `.crux/` is never written by a target build.

Packages are rebuilt when anything in the target changes, including a compiler's version output. The contents of the sysroot and system headers, libraries named by path in flags, and a compiler replaced without changing its version output are **not** detected; use `crux install --target X --force`.

## Limitations

- Meson packages cannot be built for a target yet.
- Application sources must be C or C++. Assembly files (`.s`, `.S`, `.asm`) are not accepted; use inline assembly, or put startup code in a CMake dependency.
- With `system = "none"`, CMake's compile checks build static libraries only, so a check for a function can succeed although it would not link.
- A package that needs a hosted C library, or hardcodes flags such as `-march=native`, will not work for a freestanding target unless it has an option to turn that off.
- Compiler wrappers that inject their own settings (such as Nix's `NIX_CFLAGS_COMPILE`) are not controlled by Crux. Use an unwrapped cross toolchain.
- Tested with GCC and Clang on x86-64 Linux, including a freestanding program without a C library, and with Clang 21 and lld 21 for bare-metal RV32 on QEMU ([`examples/riscv32-bare-metal`](https://github.com/ShaharyarShakir/crux/tree/main/examples/riscv32-bare-metal)). No cross GCC has been tested.
- Keep the compiler and linker at the same version. With Clang 21, an older `ld.lld` fails to link debug builds for RISC-V (`unimplemented relocation`).
- Crux 0.2.3 and older reject a manifest with `[target]` tables.
