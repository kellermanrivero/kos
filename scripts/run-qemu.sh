#!/bin/sh
# Arranca K OS en la máquina virt de QEMU (AArch64).
# Uso: run-qemu.sh <kernel.elf> [args extra de qemu...]
set -eu
KERNEL="$1"; shift

exec qemu-system-aarch64 \
    -M virt \
    -cpu cortex-a53 \
    -smp 4 \
    -m 512M \
    -display none \
    -serial mon:stdio \
    -d guest_errors \
    -kernel "$KERNEL" \
    "$@"
