#!/bin/bash
# mktcc.sh — empaqueta tcc 0.9.27 + musl para K OS (cap. 39).
#
# Descarga tcc, lo cross-compila para aarch64-linux-musl, y lo instala
# en el share 9p (~/.kos/hostshare) junto con los headers y la libc de
# musl y las TRES cintas aislantes que el capítulo documenta:
#   1. __builtin_va_list para tcc en bits/alltypes.h
#   2. la familia de relocaciones LDST*_ABS_LO12_NC en arm64-link.c
#      (GCC moderno las emite; tcc 0.9.27 es de 2017)
#   3. va_start → __va_start en stdarg.h (los builtins arm64 de tcc)
# Además deja el fuente en /host/tcc-src con un config.h autosuficiente:
# dentro de K OS, `tcc -DONE_SOURCE=1 -DTCC_TARGET_ARM64 -o tcc2
# /host/tcc-src/tcc.c` se compila a sí mismo.
set -euo pipefail

H="$HOME/.kos/hostshare"
WORK="${1:-$(mktemp -d)}"
CROSS=aarch64-unknown-linux-musl
SYSROOT=$($CROSS-gcc -print-sysroot)

cd "$WORK"
[ -d tcc-0.9.27 ] || {
  curl -sL -o tcc.tar.bz2 https://download.savannah.gnu.org/releases/tinycc/tcc-0.9.27.tar.bz2
  tar xf tcc.tar.bz2
}
cd tcc-0.9.27

# El configure decide el target con `uname`: en un Mac diría Darwin.
sed -i '' 's/^targetos=`uname`/targetos=Linux/' configure

# Cinta 2: las relocaciones que GCC 15 emite y tcc 0.9.27 no conocía.
python3 "$(dirname "$0")/patch-tcc-relocs.py" arm64-link.c

./configure --cpu=aarch64 --cross-prefix=$CROSS- --enable-static \
  --prefix=/host --sysincludepaths=/host/include:/host/lib/tcc/include \
  --libpaths=/host/lib --crtprefix=/host/lib \
  --extra-cflags="-Os -static" --extra-ldflags="-static"
make tcc

# libtcc1.a: lo compilaría el propio tcc (que aquí no corre: es aarch64).
# El shim de __arm64_clear_cache lo traduce al builtin de gcc.
$CROSS-gcc -c lib/lib-arm64.c -o lib/lib-arm64.o -I. -Os \
  -D'__arm64_clear_cache(b,e)=__builtin___clear_cache((char*)(b),(char*)(e))'
$CROSS-ar rcs lib/libtcc1.a lib/lib-arm64.o

# Despliegue.
mkdir -p "$H/lib/tcc/include" "$H/tcc-src"
aarch64-none-elf-strip -o "$H/tcc" tcc
cp lib/libtcc1.a "$H/lib/tcc/"
cp include/*.h "$H/lib/tcc/include/"
cp "$SYSROOT"/usr/lib/crt1.o "$SYSROOT"/usr/lib/crti.o \
   "$SYSROOT"/usr/lib/crtn.o "$SYSROOT"/usr/lib/libc.a "$H/lib/"
rm -rf "$H/include"; cp -R "$SYSROOT/usr/include" "$H/include"
cp tcc.c libtcc.c tccpp.c tccgen.c tccelf.c tccasm.c tccrun.c tcctools.c \
   arm64-gen.c arm64-link.c tcc.h config.h elf.h stab.h stab.def \
   libtcc.h tcctok.h "$H/tcc-src/"

# Cintas 1 y 3 + config.h autosuficiente, sobre las copias desplegadas.
python3 "$(dirname "$0")/patch-musl-tcc.py" "$H"

echo "tcc listo en $H — dentro de K OS: /host/tcc hola.c -o hola"
