#!/bin/zsh
# mkbash.sh — compila GNU bash 5.2.37 estático para K OS y lo deja en /host.
#
# Dos peleas con GCC 15, ninguna con bash:
#   - C23 es el dialecto por defecto y en C23 `f()` significa CERO argumentos;
#     bash 5.2 aún declara prototipos K&R. Remedio: -std=gnu17.
#   - El termcap embebido llama a write() sin <unistd.h>; lo que fue aviso
#     durante treinta años hoy es error. Remedio: degradarlo a aviso.
set -e

VER=5.2.37
PREFIX=aarch64-unknown-linux-musl
HOSTSHARE="$HOME/.kos/hostshare"
WORK="${1:-/tmp/kos-bash-build}"

mkdir -p "$WORK" && cd "$WORK"
[ -f "bash-$VER.tar.gz" ] || curl -sLO "https://ftpmirror.gnu.org/bash/bash-$VER.tar.gz"
[ -d "bash-$VER" ] || tar xzf "bash-$VER.tar.gz"
cd "bash-$VER"

CC=$PREFIX-gcc \
CFLAGS="-Os -std=gnu17 -Wno-error=implicit-function-declaration" \
LDFLAGS="-static" \
./configure --host=$PREFIX \
    --without-bash-malloc --disable-nls --enable-static-link

make -j8
$PREFIX-strip -o "$HOSTSHARE/bash" bash
ls -la "$HOSTSHARE/bash"
echo "listo: arranca K OS y escribe /host/bash --norc"
