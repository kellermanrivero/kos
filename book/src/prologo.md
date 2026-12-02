# Prólogo

Este libro y el código que lo acompaña son la misma cosa contada dos veces.

En 1987, Andrew Tanenbaum publicó *Operating Systems: Design and Implementation*,
un libro que venía con un sistema operativo completo —MINIX— impreso en sus
apéndices. La tesis era radical en su sencillez: **un sistema operativo se
entiende leyéndolo entero**, no estudiando abstracciones sueltas. Un estudiante
finlandés llamado Linus Torvalds leyó ese libro, y el resto es historia.

K OS sigue esa tradición, con tres giros propios:

1. **Está escrito en Rust.** El kernel, los drivers y los servicios del sistema
   son Rust `no_std`. Donde el MINIX original luchaba contra punteros salvajes,
   nosotros dejamos que el compilador pelee esa guerra. Las únicas regiones
   `unsafe` son las fronteras reales con el hardware, y el libro se detiene en
   cada una a explicar por qué es inevitable y qué invariantes la protegen.

2. **No tiene procesos; tiene agentes.** La abstracción fundamental no es el
   proceso UNIX sino el **agente**: un actor con identidad y buzón de mensajes,
   al estilo de Erlang o de Microsoft Orleans. Los "procesos" POSIX existen,
   pero como una *emulación* construida encima de los agentes — y ver POSIX
   como un caso particular, no como el fundamento, es quizá la idea más
   valiosa de todo el libro.

3. **Corre sobre hardware moderno y honesto.** La máquina `virt` de QEMU con
   CPU AArch64 y dispositivos VirtIO: el mismo entorno que usan las nubes
   reales para sus máquinas virtuales. Nada de BIOS de 1981 ni modos de
   compatibilidad; una CPU de 64 bits limpia, un árbol de dispositivos y
   colas de anillos compartidas con el hipervisor.

## De dónde viene esto

K OS empezó como "Stage0": un kernel mínimo en C que arrancaba en la máquina
`virt`, escribía por la UART y recorría el Device Tree a mano. Ese código se
conserva en [`legacy/stage0-c/`](https://github.com/kellermanrivero/virtuos)
como referencia histórica, y lo citaremos cuando contraste con la versión en
Rust (el capítulo 2, por ejemplo, arregla un pecado del parser original:
corregía el endianness del DTB *mutándolo in situ*, destruyendo la estructura
para cualquier lectura posterior).

## Cómo leer el libro

Cada capítulo sigue el mismo ritmo:

- **Motivación** — qué problema resuelve este subsistema y por qué ahora.
- **Teoría** — los conceptos, con diagramas, sin atarse a nuestro código.
- **El código** — recorrido guiado por los archivos reales del repositorio.
- **Pruébalo** — el comando exacto para ver el resultado con tus propios ojos.

El código no es un listado congelado: es el repositorio vivo. Cuando el libro
dice `kernel/src/boot.s`, abre ese archivo y léelo entero; es corto a
propósito. Cada capítulo corresponde a una etapa (*stage*) del historial de
git, así que `git log --oneline` es también el índice del libro.

## Qué necesitas

- Un Mac o Linux con [Rust](https://rustup.rs) (target `aarch64-unknown-none`),
  `qemu-system-aarch64`, y `mdbook` para leer esto en el navegador.
- Para el userland en C: un cross-compiler `aarch64-unknown-linux-musl`.
- Curiosidad y paciencia. En ese orden.

```sh
make run          # arranca K OS en QEMU
make serve-book   # abre este libro en el navegador
```

Bienvenido. Vamos a construir un sistema operativo.
