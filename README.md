# K OS

K OS es un sistema operativo educativo tipo **microkernel de agentes**, escrito en
**Rust**, para la máquina `virt` de QEMU (AArch64) con dispositivos **VirtIO**.

La idea central: en vez de procesos, la abstracción fundamental son **agentes**
(actores al estilo Erlang / Microsoft Orleans) que se comunican exclusivamente por
**mensajes asíncronos**. Los servicios del sistema — gestión de procesos POSIX,
sistema de archivos, drivers — son agentes en espacio de usuario. Una capa de
**emulación POSIX** permite ejecutar binarios estáticos de musl sin modificar.

Este repositorio es a la vez el código y un **libro en español** (estilo Minix de
Tanenbaum) que explica cada subsistema con diagramas: ver [`book/`](book/).

## Compilar y ejecutar

```sh
make run          # compila el kernel y arranca QEMU (salida por serial)
make test         # tests de los módulos puros en el host
make serve-book   # el libro, en vivo, en el navegador
```

Requisitos: Rust (target `aarch64-unknown-none`), `qemu-system-aarch64`,
`mdbook` + `mdbook-mermaid`, y para el userland C un cross-compiler
`aarch64-unknown-linux-musl`.

## Estructura

```
kernel/    microkernel en Rust no_std (agentes, mailboxes, MMU, bridge POSIX)
agents/    agentes del sistema en espacio de usuario (PEA, VFS, tty, blk, ...)
userland/  programas POSIX en C + musl (init, sh, utilidades)
book/      el libro, en español, con mdBook + Mermaid
legacy/    el "Stage0" original en C, conservado como referencia histórica
```

## Licencia

MIT — ver [LICENSE](LICENSE).
