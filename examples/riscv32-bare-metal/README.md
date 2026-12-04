# Bare-metal RISC-V example

A freestanding RV32 program with one CMake dependency, built with `crux --target` and run on QEMU's `virt` machine. It prints `VALIDATION_OK` and ends QEMU through the test finisher device, so `crux run` exits with the program's result.

## Tools

LLVM 21 (`clang`, `ld.lld`, `llvm-ar`, `llvm-ranlib`), CMake, Ninja, `qemu-system-riscv32` and `timeout` (GNU coreutils). With Nix:

```bash
nix shell nixpkgs#llvmPackages_21.clang-unwrapped nixpkgs#llvmPackages_21.lld \
          nixpkgs#llvmPackages_21.llvm nixpkgs#qemu nixpkgs#cmake nixpkgs#ninja nixpkgs#coreutils
```

Use the unwrapped Clang: the Nix-wrapped one warns that `--target` for another platform may not work. Keep the compiler and `ld.lld` at the **same** LLVM version. An older `ld.lld` cannot link debug builds: Clang 21 emits RISC-V relocations 60 and 61 (`R_RISCV_SET_ULEB128`, `R_RISCV_SUB_ULEB128`) in debug information, and lld 9 fails with `unimplemented relocation: Unknown (60)`.

## Run

```bash
crux run --target riscv32_virt            # debug
crux run --target riscv32_virt --release
```

## Files

| File | Purpose |
|---|---|
| `crux.toml` | `[target.riscv32_virt]`: triple, CPU/ABI flags, linker script, QEMU run command |
| `src/main.c` | Entry point (`_start`), UART output at `0x10000000`, test finisher at `0x100000` |
| `linker/virt.ld` | RAM at `0x80000000`, global pointer, stack top |
| `dep/tinydep` | A static CMake library, built for the target |
| `scripts/run-qemu.sh` | Boots the program with `-bios none` |
