# Userland POSIX de K OS: binarios musl estáticos.
CC      := aarch64-unknown-linux-musl-gcc
CFLAGS  := -static -no-pie -Os -Wall
OUT     := build

PROGS   := hello fcat init sh ls cat echo actors cow wc sigdemo bench pwd dns spin eintr http syscalls restart rm mkdir mount rand keys draw posix aga

all: $(PROGS:%=$(OUT)/%)

$(OUT)/%: %.c | $(OUT)
	$(CC) $(CFLAGS) -o $@ $<

$(OUT):
	mkdir -p $(OUT)

clean:
	rm -rf $(OUT)

.PHONY: all clean
