#!/bin/sh
# Boots the program on QEMU's virt machine. The program ends QEMU through the
# test finisher device, so QEMU's exit status is the program's result; the
# timeout only guards against a hang.
set -eu
exec timeout 10 qemu-system-riscv32 -machine virt -nographic -bios none \
    -serial mon:stdio -kernel "$1"
