# K OS — build driver
TARGET  := aarch64-unknown-none-softfloat
PROFILE := release
KERNEL  := target/$(TARGET)/$(PROFILE)/kernel
IMAGE   := target/$(TARGET)/$(PROFILE)/kos.img
OBJCOPY := aarch64-none-elf-objcopy

.PHONY: all build run gdb test clippy book serve-book clean

all: build

# El ELF conserva los símbolos (para gdb); la imagen plana con cabecera
# Linux-AArch64 es lo que arranca QEMU (así nos pasa DTB e initrd en x0).
build:
	cargo build --$(PROFILE) --target $(TARGET) -p kernel
	$(OBJCOPY) -O binary $(KERNEL) $(IMAGE)

run: build
	scripts/run-qemu.sh $(IMAGE)

# Espera a gdb/lldb en :1234 (usar `aarch64-none-elf-gdb $(KERNEL)` + target remote :1234)
gdb: build
	scripts/run-qemu.sh $(IMAGE) -S -s

# Tests de módulos puros (parsers, allocators) en el host
test:
	cargo test -p kernel --lib --target $(shell rustc -vV | sed -n 's/host: //p')

clippy:
	cargo clippy --target $(TARGET) -p kernel

book:
	mdbook build book

serve-book:
	mdbook serve book --open

clean:
	cargo clean
	rm -rf book/book
