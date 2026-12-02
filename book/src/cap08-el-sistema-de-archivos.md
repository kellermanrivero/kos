# Capítulo 8 — El sistema de archivos

"Todo es un archivo" es el eslogan de UNIX. Este capítulo lo traduce al
idioma de K OS: **todo archivo es una conversación**. Abrir, leer, listar
un directorio y teclear en la consola se convierten en mensajes entre tres
agentes — VFS, ramfs y tty — sin que el kernel sepa qué es una ruta.

## 8.1 El reparto de papeles

```mermaid
flowchart LR
    P["programa musl<br/>(open/read/getdents)"] -->|syscalls Linux| B["kernel<br/>puente POSIX"]
    B <-->|"OPEN/READ/READDIR/STAT"| V["VFS (2)<br/>tabla de fds"]
    V <-->|"LOOKUP/FREAD/FREADDIR"| R["ramfs (4)<br/>el cpio, parseado"]
    V <-->|"WRITE / READ"| T["tty (3)<br/>disciplina de línea"]
```

- El **VFS** es el único que sabe *de quién* es cada descriptor: una tabla
  fija de 128 fds `{dueño, nodo, posición}`. El dueño no es un pid — es el
  `from` firmado por el kernel en cada mensaje (capítulo 6): un agente no
  puede leer los fds de otro ni mintiendo.
- El **ramfs** demuestra la tesis microkernel: el kernel le mapea el cpio
  del initramfs (solo lectura, sin copiar — las mismas páginas físicas) y
  *todo* el conocimiento del formato vive en espacio de usuario. Su "id de
  nodo" es descaradamente simple: el índice de la entrada en el archivo.
- El **tty** gana la mitad que le faltaba: la entrada.

Los papeles de cada conversación están en `kos-abi` (`tag::*`): `OPEN`,
`READ`, `READDIR`, `STAT` entre puente y VFS; `LOOKUP`, `FREAD`,
`FREADDIR` entre VFS y cualquier sistema de archivos. Cuando llegue ext2
(capítulo 10) hablará exactamente el mismo idioma y el VFS no cambiará.

## 8.2 Una decisión de ingeniería: los datos viajan inline

¿Cómo vuelve el contenido de un archivo, si un mensaje son 64 bytes? La
respuesta de este capítulo: **en trozos de 32 bytes, dentro del mensaje**.
Un `read()` de 4 KB son ~128 viajes de ida y vuelta.

Es la decisión *correcta* para hoy, y el libro la defiende: la alternativa
(copias entre dominios arbitradas por el kernel, los *grants* de MINIX)
añade una superficie entera de API con permisos, revocación y condiciones
de carrera. Primero lo simple que funciona y se entiende; el capítulo 10,
con un disco de verdad empujando megabytes, pagará el peaje de la
optimización. Mientras tanto, leer el `/etc/motd` entero cuesta dos
mensajes y nadie lo nota.

## 8.3 El VFS nunca espera al teclado

Hay una asimetría deliciosa en cómo el VFS habla con sus dos proveedores:

- Con **ramfs**, RPC bloqueante (`call`): un LOOKUP se contesta en
  microsegundos; esperar es barato y el código queda lineal.
- Con **tty**, *jamás*: un `read(0, ...)` puede tardar minutos (lo que
  tardes en teclear). Si el VFS esperase, **todo el sistema de archivos se
  congelaría** mientras tanto. En su lugar, reenvía el READ al tty con
  `corr = solicitante` y sigue atendiendo; cuando el tty por fin tiene una
  línea, responde, y el VFS solo enruta la respuesta a quien apuntaba la
  correlación.

Esta es la lección de actores más importante del capítulo: **un actor que
bloquea en nombre de un cliente lento bloquea a todos sus clientes**. La
regla de la casa: bloquearse solo con quien contesta rápido.

## 8.4 El tty entra en modo cocinado

La entrada estrena el camino completo de una interrupción del capítulo 6:
tecla → IRQ 33 → el kernel enmascara y notifica → el agente tty drena el
registro de datos, y **cocina**:

- **eco** (ver lo que tecleas no es magia: alguien lo reescribe),
- **backspace** (`\x08 \x08`: retrocede, borra con un espacio, retrocede),
- y la regla canónica: la línea no existe para nadie hasta el **Enter**.

Lo tecleado pasa a un anillo de bytes "cocinados"; los `READ` que llegaron
antes de tiempo esperan en una pequeña cola de pendientes y se contestan
cuando hay material. El driver es un actor puro: cada mensaje (tecla o
petición) actualiza estado y quizá emite respuestas; nunca espera nada.

Detalle de hardware con moraleja: el PL011 con FIFO solo interrumpe al
llenarse 1/8 de ella — tecleando a mano, *nunca*. Por eso existe la
interrupción de *timeout* (RT), y por eso el tty apaga las FIFOs (modo
carácter: cada tecla interrumpe). Y nuestra prueba automatizada descubrió
otra: si el texto llega por la serial **antes** de que el tty configure la
UART, se pierde en una FIFO que el cambio de modo vacía. El hardware no
guarda nada para quien aún no ha nacido.

## 8.5 El puente crece (y musl pide cosas raras)

Nuevas syscalls traducidas en [`kernel/src/abi.rs`](https://github.com/kellermanrivero/virtuos):
`openat` (lee la ruta del dominio del llamador, byte a byte — una cadena
puede acabar al borde de una página sin mapear), `read`, `close`,
`getdents64` (el puente fabrica los `linux_dirent64` que musl espera,
alineados a 8), `fstat`/`newfstatat` (un `struct stat` de 128 bytes con lo
poco que sabemos), `faccessat`.

Y las sorpresas de bring-up, cortesía del log de syscalls desconocidas: el
`readdir()` de musl no usa el heap de `brk` — su malloc moderno vive de
**`mmap` anónimo**. Así que cada agente POSIX gana una región mmap (un
cursor desde `0x10_0000_0000`) y los stubs honestos de rigor (`fcntl`,
`mprotect`, `munmap`-que-fuga-con-orgullo, documentados como tales).

## 8.6 Pruébalo

```sh
$ make run      # y teclea cuando pregunte
```

```text
--- /etc/motd ---
Bienvenido a K OS: un microkernel de agentes.
--- ls / ---
  bin/
  boot/
  etc/
escribe algo: hola microkernel
dijiste: hola microkernel
```

Cuenta los dominios que cruzó esa línea del motd: ramfs la leyó de las
páginas del initramfs, el VFS la encaminó, el puente la copió al buffer de
`fcat`, y `fcat` la escribió de vuelta por el VFS hacia el tty. Cuatro
agentes, un kernel, cero conocimiento compartido.

> **Para experimentar:** teclea una línea con errores y corrígela con
> backspace antes del Enter — el programa recibe la versión corregida
> (eso ES el modo cocinado). Abre `/boot/vfs` con fcat y mira un ELF por
> la consola. Sube `MAX_FDS` a 8 y agota descriptores.

Ya se puede leer y escribir. Falta la pieza central de UNIX: **crear
procesos**. fork, exec, wait — y con ellos, por fin, el shell. El PEA
despierta en el próximo capítulo.
