# Capítulo 1 — El arranque

Hay un momento, unos microsegundos después del encendido, en que la CPU
ejecuta tu primera instrucción sin que exista *nada*: ni pila, ni memoria
inicializada, ni consola, ni siquiera la certeza de en qué modo está el
procesador. Este capítulo recorre el camino desde ese vacío hasta un `println!`
de Rust.

## 1.1 La máquina que nos toca

K OS corre en la máquina **`virt`** de QEMU: una placa "ideal" para
virtualización, sin la arqueología de un PC. Su mapa de memoria (lo
confirmaremos leyendo el Device Tree en el capítulo 2) es así:

```
0x0000_0000 ┌──────────────────────────┐
            │ flash                    │
0x0800_0000 ├──────────────────────────┤
            │ GICv2 (interrupciones)   │  ← capítulo 3
0x0900_0000 ├──────────────────────────┤
            │ UART PL011               │  ← nuestra consola
0x0A00_0000 ├──────────────────────────┤
            │ virtio-mmio × 32         │  ← capítulo 10
            ├──────────────────────────┤
            │ PCIe, RTC, fw-cfg, ...   │
0x4000_0000 ├──────────────────────────┤
            │ RAM (512 MB para         │
            │ nosotros; configurable)  │
            └──────────────────────────┘
```

Dos direcciones hay que memorizar: la RAM empieza en `0x4000_0000`, y la UART
vive en `0x0900_0000`.

## 1.2 Niveles de excepción: la escalera de privilegio

AArch64 organiza el privilegio en **niveles de excepción** (*Exception
Levels*):

```mermaid
flowchart TB
    EL3["EL3 — firmware / Secure Monitor"]
    EL2["EL2 — hipervisor"]
    EL1["EL1 — kernel  ◄ aquí vive K OS"]
    EL0["EL0 — usuario ◄ aquí viven los agentes"]
    EL3 --> EL2 --> EL1 --> EL0
```

Solo se cambia de nivel mediante una **excepción** (hacia arriba) o la
instrucción **`eret`** (hacia abajo). Esa asimetría es la base de toda la
seguridad del sistema: un agente en EL0 *no puede* decidir ejecutar código de
EL1; solo puede provocar una excepción (una syscall, un fallo de página) y
esperar a que el kernel decida.

QEMU `-M virt` nos entrega el control normalmente en EL1. Pero si alguien
arranca con `virtualization=on`, apareceremos en EL2 — por eso `boot.s`
comprueba `CurrentEL` y, si está en EL2, configura lo mínimo (registro
`HCR_EL2.RW=1`: "EL1 será AArch64") y desciende con `eret`. Escribir el
arranque para *ambos* casos cuesta diez instrucciones y elimina una clase
entera de sorpresas.

## 1.3 El contrato de arranque: la cabecera `Image` de Linux

¿Cómo sabe QEMU dónde cargar nuestro kernel y qué registros prepararle? Aquí
hay una sutileza que descubrimos empíricamente (y que vale un capítulo de
guerra): si le pasas a `-kernel` un **ELF**, QEMU lo carga en sus direcciones
y salta a su entry point... *sin pasarte nada en los registros* (`x0 = 0`).
En cambio, si el archivo parece un **kernel Linux** — una imagen plana con la
cabecera `Image` de AArch64 — QEMU activa su protocolo de arranque Linux:

- carga la imagen en `base_de_RAM + text_offset`,
- coloca el **DTB** en RAM y pone su dirección en **`x0`**,
- y (cuando usemos `-initrd`, capítulo 7) carga el initramfs y anota sus
  direcciones en el nodo `/chosen` del DTB.

La cabecera son 64 bytes al principio de la imagen, definidos en
[`kernel/src/boot.s`](https://github.com/kellermanrivero/virtuos):

```asm
_start:
    b       .Lentry                 // code0: saltar sobre la cabecera
    .long   0                       // code1
    .quad   0x80000                 // text_offset: offset desde la base de RAM
    .quad   __image_size            // image_size (incluye .bss y pila)
    .quad   2                       // flags: little-endian, páginas de 4K
    .quad   0, 0, 0                 // reservados
    .ascii  "ARM\x64"               // magic
    .long   0                       // reservado
```

El Makefile compila el ELF (que conservamos para depurar con gdb) y lo
convierte en imagen plana con `objcopy -O binary`. Las dos primeras palabras
son *instrucciones ejecutables* — la CPU literalmente ejecuta la cabecera, y
`code0` es un salto que la esquiva. El magic `"ARM\x64"` al final es lo que
QEMU busca.

## 1.4 `boot.s`, paso a paso

Todo el ensamblador de arranque cabe en una pantalla. Sus cuatro trabajos:

```mermaid
flowchart LR
    A["aparcar cores<br/>secundarios"] --> B["¿EL2?<br/>bajar a EL1"] --> C["limpiar .bss"] --> D["montar pila<br/>→ bl kmain"]
```

**Aparcar los cores.** La máquina puede tener varios CPUs; de momento K OS es
mono-core. `mpidr_el1` identifica al core; todos menos el 0 entran en un bucle
`wfe` (*wait for event*: duerme hasta que algo pase). En el epílogo (SMP) los
despertaremos con `sev`.

**Limpiar `.bss`.** El ELF no almacena las variables globales que valen cero;
solo anota "aquí van N bytes de ceros". Alguien tiene que ponerlos, y ese
alguien somos nosotros: Rust *asume* que una `static` sin inicializar explícito
vale su valor inicial, y violar eso es corrupción silenciosa. El bucle recorre
de `__bss_start` a `__bss_end` — símbolos que define el linker script —
escribiendo `xzr` (el registro cero).

**La pila.** `ldr x1, =__stack_top; mov sp, x1`. Sin pila no hay funciones;
es la última frontera antes de poder escribir código normal. Nota el detalle:
en todo este camino **jamás tocamos `x0`**, porque ahí viene la dirección del
DTB y es el único argumento de `kmain(dtb: *const u8)`.

## 1.5 El linker script: decidir dónde vive cada byte

[`kernel/kernel.ld`](https://github.com/kellermanrivero/virtuos) le dice al
linker el *layout* físico: el kernel se enlaza en `0x4008_0000` (el mismo
hueco de 512 KB sobre la base de la RAM que usa Linux, dejando sitio al DTB),
`.text` primero — con `KEEP(*(.text.boot))` forzando que `_start` sea el
byte 0 de la imagen —, luego `.rodata`, `.data`, `.bss` (delimitada por
`__bss_start`/`__bss_end`) y 512 KB de pila de arranque. También calcula
`__image_size`, que la cabecera `Image` necesita para que el cargador reserve
espacio para `.bss` y pila (¡que no viajan en el binario!).

## 1.6 La consola: PL011

Para *ver* algo necesitamos la UART. El PL011 es un periférico **MMIO**
(*memory-mapped I/O*): registros de hardware que aparecen como direcciones de
memoria. Escribir un byte en `0x0900_0000` (registro `DR`) lo envía por la
línea serie; QEMU lo pinta en nuestra terminal.

Dos lecciones de driver ya en el capítulo 1
([`kernel/src/uart.rs`](https://github.com/kellermanrivero/virtuos)):

1. **Hay que inicializar el hardware.** El Stage0 en C escribía en `DR` a
   ciegas y QEMU, ejecutado con `-d guest_errors`, protestaba: *"PL011 data
   written to disabled UART"*. `uart::init()` programa divisores de baudios,
   formato 8N1, FIFOs, y habilita TX/RX — en QEMU casi da igual, en hardware
   real es la diferencia entre funcionar y el silencio.

2. **Hay que respetar el flujo.** Antes de cada byte esperamos a que la FIFO
   de transmisión tenga sitio (bit `TXFF` del Flag Register). Y todo acceso es
   `read_volatile`/`write_volatile`: le prohíben al compilador cachear o
   reordenar accesos que *parecen* memoria pero son hardware con efectos.

Encima de `putc` montamos el `core::fmt::Write` de Rust, y con él los macros
`print!`/`println!` de siempre. El panic handler también imprime — desde ya,
ningún error será silencioso.

## 1.7 Rust sin mundo: `no_std`, `no_main`

La primera línea de `kernel/src/main.rs` es una declaración de independencia:

```rust
#![no_std]   // sin biblioteca estándar: no hay OS debajo (¡somos el OS!)
#![no_main]  // sin main() de C: nuestra entrada es _start, en boot.s
```

`no_std` nos deja con `core`: el Rust puro — tipos, traits, `Option`,
`Result`, formateo — sin nada que requiera un sistema operativo (ni archivos,
ni hilos, ni heap... todavía; el heap lo construiremos nosotros en el
capítulo 4). El perfil de compilación fija `panic = "abort"`: sin unwinding,
un pánico del kernel termina en nuestro `#[panic_handler]`.

## 1.8 Pruébalo

```sh
$ make run
```

```text
K OS — microkernel de agentes (AArch64, QEMU virt)
por Kellerman Rivero

[kernel] DTB en 0x48000000
[kernel] nada más que hacer por ahora; durmiendo.
```

Ese `0x48000000` en `x0` es QEMU cumpliendo el protocolo de arranque: ahí nos
espera el Device Tree. En el próximo capítulo vamos a leerlo — correctamente,
sin mutarlo — para que el kernel descubra el hardware en vez de suponerlo.

> **Para experimentar:** cambia el texto del banner y `make run`. Provoca un
> pánico (`panic!("hola caos")`) y mira el handler en acción. Arranca con
> `scripts/run-qemu.sh target/aarch64-unknown-none/release/kos.img -machine virtualization=on`
> para entrar por la rama EL2 de `boot.s`.
