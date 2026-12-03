# K OS — build driver
TARGET   := aarch64-unknown-none-softfloat
PROFILE  := release
KERNEL   := target/$(TARGET)/$(PROFILE)/kernel
IMAGE    := target/$(TARGET)/$(PROFILE)/kos.img
INITRAMFS:= target/initramfs.cpio
DISK     := target/disk.img
DISK2    := target/disk2.img
MKE2FS   := $(shell command -v mke2fs 2>/dev/null || echo /opt/homebrew/opt/e2fsprogs/sbin/mke2fs)
OBJCOPY  := aarch64-none-elf-objcopy
AGENTS   := pea vfs tty ramfs blk ext2 silo net gdir rng input gpu ninep

.PHONY: all build agents userland initramfs disk redisk run gdb test clippy book serve-book clean

all: build initramfs disk

# El ELF conserva los símbolos (para gdb); la imagen plana con cabecera
# Linux-AArch64 es lo que arranca QEMU (así nos pasa DTB e initrd en x0).
build:
	cargo build --$(PROFILE) --target $(TARGET) -p kernel
	$(OBJCOPY) -O binary $(KERNEL) $(IMAGE)

agents:
	cargo build --$(PROFILE) --target $(TARGET) $(AGENTS:%=-p %)

userland:
	$(MAKE) -C userland

# El initramfs: agentes del sistema en boot/, programas POSIX en bin/.
initramfs: agents userland
	rm -rf target/initramfs
	mkdir -p target/initramfs/boot target/initramfs/bin target/initramfs/etc
	for a in $(AGENTS); do cp target/$(TARGET)/$(PROFILE)/$$a target/initramfs/boot/; done
	cp userland/build/* target/initramfs/bin/
	printf 'Bienvenido a K OS: un microkernel de agentes.\n' > target/initramfs/etc/motd
	python3 -c "import sys; sys.stdout.write('K OS: control por mensajes, datos por grants.\n' * 4500)" > target/initramfs/etc/grande.txt
	python3 scripts/mkinitramfs.py $(INITRAMFS) target/initramfs

# El disco: un ext2 de verdad, poblado sin montar nada (mke2fs -d).
# Desde el cap. 21 el disco PERSISTE entre arranques (ya escribimos en
# él): solo se regenera si no existe. `make redisk` lo rehace de cero.
disk: $(DISK) $(DISK2)

$(DISK):
	rm -rf target/diskroot
	mkdir -p target/diskroot/docs
	printf 'Hola desde un disco virtio-blk con ext2.\nCada byte de este archivo viajo: shell -> VFS -> ext2 -> blk -> virtqueue -> QEMU.\n' > target/diskroot/README
	printf 'K OS: microkernel de agentes.\n' > target/diskroot/docs/nota.txt
	python3 -c "import sys; sys.stdout.write('sectores que viajan por una cadena de grants\n' * 4500)" > target/diskroot/grande.txt
	python3 -c "import sys; sys.stdout.write('la cache de bloques me recuerda\n' * 750)" > target/diskroot/mediano.txt
	touch target/diskroot/silo.store target/diskroot/silo2.store
	mkdir -p target/diskroot/tmp
	$(MKE2FS) -q -F -b 1024 -t ext2 -d target/diskroot -I 128 $(DISK) 1m

$(DISK2):
	rm -rf target/disk2root
	mkdir -p target/disk2root/datos
	printf 'Soy el SEGUNDO disco: mismo driver, mismo ext2, otros slots.\n' > target/disk2root/README2
	printf 'la tabla de montajes me encontro\n' > target/disk2root/datos/nota.txt
	$(MKE2FS) -q -F -b 1024 -t ext2 -d target/disk2root -I 128 $(DISK2) 1m

redisk:
	rm -f $(DISK) $(DISK2)
	$(MAKE) disk

# La carpeta compartida con el host (cap. 36): se monta en /host.
# El share 9p vive en APFS, no en el repo (cap. 38): el volumen exFAT
# no sabe de symlinks, y la ventanilla POSIX completa los necesita.
HOSTSHARE := $(HOME)/.kos/hostshare

$(HOSTSHARE):
	mkdir -p $(HOSTSHARE)
	printf 'Hola desde tu Mac: este archivo NO vive en ninguna imagen de disco.\n' > $(HOSTSHARE)/desde-el-mac.txt
	@if [ -d target/hostshare ]; then cp -R target/hostshare/ $(HOSTSHARE)/; fi

run: build initramfs disk $(HOSTSHARE)
	scripts/run-qemu.sh $(IMAGE) -initrd $(INITRAMFS) \
	  -drive if=none,file=$(DISK),format=raw,id=hd0 \
	  -device virtio-blk-device,drive=hd0 \
	  -drive if=none,file=$(DISK2),format=raw,id=hd1 \
	  -device virtio-blk-device,drive=hd1 \
	  -netdev user,id=n0 -device virtio-net-device,netdev=n0 \
	  -device virtio-rng-device \
	  -device virtio-keyboard-device \
	  -device virtio-gpu-device \
	  -fsdev local,path=$(HOSTSHARE),security_model=none,id=fs0 \
	  -device virtio-9p-device,fsdev=fs0,mount_tag=host

# Espera a gdb/lldb en :1234 (usar `aarch64-none-elf-gdb $(KERNEL)` + target remote :1234)
gdb: build initramfs
	scripts/run-qemu.sh $(IMAGE) -S -s -initrd $(INITRAMFS)

# Tests de módulos puros (parsers, allocators) en el host
test:
	cargo test -p kernel --lib -p kos-fmt --target $(shell rustc -vV | sed -n 's/host: //p')

clippy:
	cargo clippy --target $(TARGET) -p kernel

book:
	mdbook build book

serve-book:
	mdbook serve book --open

clean:
	cargo clean
	$(MAKE) -C userland clean
	rm -rf book/book target/initramfs $(INITRAMFS) target/diskroot $(DISK)
