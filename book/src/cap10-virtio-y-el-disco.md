# Capítulo 10 — VirtIO y el disco

La máquina se llama `virt` por algo. Este capítulo conecta K OS con su
primer dispositivo "de verdad" — un disco — usando el protocolo que mueve
el almacenamiento y la red de prácticamente toda la nube: **VirtIO**. Y lo
hace a la manera de la casa: el driver es un agente, el sistema de
archivos es otro, y entre el shell y los platos giratorios (imaginarios)
hay cinco dominios de protección conversando.

## 10.1 VirtIO: dejar de fingir hardware

Un hipervisor clásico emulaba controladores reales (IDE, SATA...) y el
huésped ejecutaba drivers pensados para hardware físico: miles de accesos
MMIO por operación, cada uno una salida al hipervisor. **VirtIO** (Rusty
Russell, 2008) cambió el contrato: ya que ambos lados saben que esto es
virtual, hablemos un protocolo diseñado para ello — estructuras en la
memoria del huésped que el hipervisor lee directamente, y salidas solo
cuando hay que avisar.

El corazón es la **virtqueue** (cola partida):

```mermaid
flowchart LR
    subgraph RAM["memoria del huésped (DMA)"]
        D["<b>desc[]</b><br/>tabla de descriptores:<br/>(addr física, len, flags, next)"]
        A["<b>avail</b><br/>anillo del driver:<br/>'estos descriptores van'"]
        U["<b>used</b><br/>anillo del dispositivo:<br/>'estos ya están'"]
    end
    DRV["driver (agente blk)"] -->|escribe| D
    DRV -->|publica idx| A
    DEV["dispositivo (QEMU)"] -->|lee| D
    DEV -->|completa| U
    DRV -->|"QueueNotify (MMIO)"| DEV
    DEV -->|"IRQ 79"| DRV
```

Una petición de bloque son **tres descriptores encadenados**: la cabecera
(tipo=leer, sector N — el dispositivo la lee), el buffer de 512 bytes (el
dispositivo lo *escribe*), y un byte de estado. El driver los publica en
`avail`, toca `QueueNotify`, y el dispositivo — cuando termina — avanza
`used` y dispara la interrupción.

Nótese la palabra **física**: los descriptores llevan direcciones que el
dispositivo usa por detrás del MMU. Un agente solo conoce sus virtuales —
de ahí la syscall nueva `alloc_dma(va, len) → pa`: marcos contiguos,
mapeados en el dominio del driver, con su física de vuelta. Tres páginas
bastan: anillos, cabecera, buffer y estado.

## 10.2 Un driver que es un agente

[`agents/blk/src/main.rs`](https://github.com/kellermanrivero/virtuos)
sigue el guion de todo driver K OS (como el tty del cap. 8): `map_phys`
para sus registros, `irq_subscribe(79)`, y un bucle de mensajes. La
inicialización es el apretón de manos virtio-mmio *legacy*: comprobar
magic (`0x74726976`: "virt" en ASCII, al revés), resetear, `ACK`,
`DRIVER`, montar la cola (`QueuePFN = pa >> 12`), `DRIVER_OK`.

La espera de completación es puro capítulo 6: tras `QueueNotify`, el
driver consulta `used.idx` y, si aún no avanzó, **`receive(FROM_KERNEL)`**
— duerme hasta que la IRQ llegue como mensaje. En QEMU con TCG la
petición suele completarse *dentro* de la escritura a QueueNotify, así
que el mensaje de IRQ puede llegar "tarde": el bucle principal lo ignora
con elegancia. Las `fence(SeqCst)` alrededor de los anillos no son
decoración: driver y dispositivo comparten memoria sin locks, y el orden
de las escrituras ES el protocolo.

Dos cicatrices de bring-up para la colección: (1) los slots virtio-mmio
van cada 0x200 bytes y QEMU coloca el disco en el **último** — mapear la
página no basta, hay que sumar el offset dentro de ella (el primer boot
murió con "no es virtio" por leer el slot 24 en vez del 31); (2) la IRQ
se averigua del DTB (79 = SPI 47), nunca se supone.

## 10.3 ext2: un formato con cuarenta años de dignidad

El segundo agente nuevo ([`agents/ext2/src/main.rs`](https://github.com/kellermanrivero/virtuos))
no sabe nada de virtqueues: pide bytes al blk por mensajes (`BLK_READ
{offset, len}` — con un caché de sector en el driver que vuelve barato el
acceso secuencial) y entiende el disco como **ext2**:

```text
┌───────────┬────────────┬─────────┬──────────────┬─────────────────┐
│ boot(1K)  │ superbloque│ descr.  │ bitmaps      │ tabla de inodos │ bloques...
│           │ magic EF53 │ grupos  │              │ inodo 2 = raíz  │
└───────────┴────────────┴─────────┴──────────────┴─────────────────┘
```

Un **inodo** (128 bytes) es un archivo sin nombre: modo, tamaño y 15
punteros a bloques — 12 directos y los indirectos. Un **directorio** es
un archivo cuyo contenido son entradas `(inodo, nombre)`: los nombres
viven fuera de los inodos, y por eso los hard links son naturales.
Nuestro lector soporta directos + indirecto simple (archivos hasta
~268 KB) y es de solo lectura — suficiente para entender el formato con
las manos, y el `write` es el gran ejercicio pendiente.

Lo importante arquitectónico: ext2 habla **exactamente el mismo
protocolo** que el ramfs (`LOOKUP`/`FREAD`/`FREADDIR`). El VFS solo
aprendió una tabla de rutas de dos líneas (`disk/...` → agente 6) y a
inyectar la entrada sintética `disk` al listar la raíz. Para él, un
sistema de archivos es *cualquiera que conteste a tres preguntas*.

## 10.4 Pruébalo

La imagen se fabrica sin montar nada (`mke2fs -d`, del paquete
e2fsprogs) y QEMU la expone como virtio-blk — ver el `Makefile`:

```sh
$ make run
```

```text
[kernel] disco virtio-blk en 0xa003e00 (irq 79)
[blk] virtio-blk listo
[ext2] montado (ro)
K$ ls /
bin/  boot/  etc/  disk/
K$ cat /disk/README
Hola desde un disco virtio-blk con ext2.
Cada byte de este archivo viajo: shell -> VFS -> ext2 -> blk -> virtqueue -> QEMU.
K$ ls /disk/docs
nota.txt
```

El README no miente. Síguele la pista a un byte: `cat` hace `read()` →
puente → VFS → ext2 (que resuelve inodo y bloque) → blk (que arma tres
descriptores y toca QueueNotify) → QEMU escribe el sector en el buffer
DMA → IRQ 79 → mensaje → el byte remonta la misma escalera. **Cinco
dominios de protección**, y si el driver de disco explotara mañana, el
kernel ni se despeinaría.

¿Lento? Cada 32 bytes viajan en un mensaje: es el precio confesado del
capítulo 8, hoy más visible. Los remedios honestos — páginas compartidas
otorgadas (*grants*), un caché de bloques en el ext2 — son los ejercicios
estrella del epílogo.

Queda un capítulo: elevar la mirada de los procesos POSIX a lo que este
kernel realmente sabe hacer — miles de agentes ligeros, supervisados, al
estilo Erlang. El silo.
