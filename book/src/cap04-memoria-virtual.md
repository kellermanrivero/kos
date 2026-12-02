# Capítulo 4 — Memoria virtual

Los agentes del capítulo 0 prometen aislamiento: el estado de cada uno es
privado y nadie puede tocarlo. Esa promesa no la cumple el software — la
cumple una pieza de hardware: el **MMU**. Este capítulo lo enciende, muda el
kernel a la "mitad alta" del espacio de direcciones, y construye los dos
allocators sobre los que se apoyará todo lo demás.

## 4.1 Traducción: del nombre al lugar

Con el MMU encendido, ninguna instrucción toca direcciones físicas: toda
dirección es **virtual** y pasa por un traductor. La unidad de traducción es
la **página** (4 KB para nosotros), y el mapa es un árbol de hasta 4 niveles
que el hardware recorre solo (*page table walk*):

```mermaid
flowchart LR
    VA["VA de 48 bits<br/>[47:39|38:30|29:21|20:12|11:0]"]
    L0["L0<br/>512 entradas"] --> L1["L1<br/>512 entradas"] --> L2["L2"] --> L3["L3"]
    VA -->|bits 47:39| L0
    L3 -->|"PA de la página"| PA["física + offset [11:0]"]
    L1 -.->|"o un BLOQUE de 1 GB"| PA
```

Cada entrada de 64 bits dice: *esto es una tabla* (sigue bajando), *esto es
un bloque* (1 GB en L1, 2 MB en L2 — traducción terminada), o *esto no está
mapeado* (fault → capítulo 3). Los bits restantes describen permisos
(¿escribible? ¿ejecutable? ¿accesible desde EL0?) y el **tipo de memoria**.

AArch64 tiene una elegancia que x86 no: **dos raíces a la vez**. `TTBR0`
traduce la mitad baja (direcciones que empiezan en `0x0000...`) y `TTBR1` la
mitad alta (`0xffff...`). La arquitectura nos está regalando el diseño del
sistema: **abajo los agentes, arriba el kernel** — cambiar de agente será
cambiar TTBR0 sin tocar jamás TTBR1.

```text
0xffff_ffff_ffff_ffff ┌─────────────────────────┐
                      │  KERNEL (TTBR1)         │  mapa lineal:
0xffff_0000_0000_0000 ├─── VA = PA + 2⁶⁴-2⁴⁸ ───┤  todo el físico, fijo
                      │   (agujero no canónico) │
0x0000_ffff_ffff_ffff ├─────────────────────────┤
                      │  AGENTE (TTBR0)         │  distinto por agente
0x0000_0000_0000_0000 └─────────────────────────┘
```

El kernel usa un **mapa lineal**: la física `pa` se ve en la virtual
`0xffff_0000_0000_0000 + pa` ([`kernel/src/mm/mod.rs`](https://github.com/kellermanrivero/virtuos):
`pa_to_va`/`va_to_pa` — dos sumas, cero magia). La UART ya no está en
`0x0900_0000` sino en `0xffff_0000_0900_0000`, y así todos los MMIO.

## 4.2 Tipos de memoria: la lección del capítulo 2, explicada

El atributo de tipo resuelve el misterio de la "emboscada de alineación". El
registro `MAIR_EL1` define una paleta de tipos y cada entrada de tabla elige
uno por índice:

- **Normal** (RAM): se puede cachear, reordenar, leer especulativamente,
  acceder sin alinear. Todo lo que el compilador asume.
- **Device-nGnRnE** (MMIO): nada de eso. Cada acceso llega al dispositivo,
  completo, en orden y alineado — leer un registro de hardware puede tener
  efectos (¡GICC_IAR *entrega* la interrupción al leerse!), así que
  "optimizar" accesos sería corromper el mundo.

Con el MMU apagado todo era Device: por eso los accesos desalineados de LLVM
abortaban. Ahora la RAM es Normal y esa restricción desaparece — pero nuestro
mapa marca las regiones MMIO como Device, que es exactamente lo que deben ser.

## 4.3 El arranque en dos mundos

El movimiento delicado del capítulo: el kernel ahora se **enlaza** en
`0xffff_0000_4008_0000` pero QEMU lo **carga** en el físico `0x4008_0000`.
Hasta encender el MMU, cada símbolo absoluto miente — trae 16 bits de más.
[`kernel/src/boot.s`](https://github.com/kellermanrivero/virtuos) lo resuelve
con una máscara (`PA = VA & 0x0000_ffff_ffff_ffff`, macro `phys_addr`) y
ejecuta la secuencia sagrada:

1. Construir las tablas mínimas: **una L1 compartida** con dos bloques de
   1 GB — `[0]` = MMIO como Device, `[1]` = RAM como Normal — y dos L0 que la
   apuntan. Tres páginas, reservadas dentro de `.bss` (así el propio bucle de
   limpieza las deja a cero).
2. `TTBR0` ← identidad (VA baja = PA, para sobrevivir al encendido),
   `TTBR1` ← mitad alta, `MAIR` ← la paleta, `TCR` ← la geometría (VA de 48
   bits, gránulo 4K).
3. `tlbi vmalle1` (vaciar traducciones viejas), barreras, y
   `SCTLR_EL1.M|C|I = 1`: **MMU y caches, encendidos**.
4. El PC sigue en físico — válido gracias a la identidad. Un `ldr/br` con
   dirección absoluta salta a la mitad alta, se monta la pila (ya alta) y
   Rust despierta en su nuevo mundo.

```mermaid
sequenceDiagram
    participant B as boot.s (en PA)
    participant MMU
    participant R as Rust (en VA alta)
    B->>B: tablas: identidad + mitad alta
    B->>MMU: TTBR0/TTBR1/MAIR/TCR
    B->>MMU: SCTLR.M=1 (¡clic!)
    Note over B: el PC sigue en PA,<br/>la identidad lo salva
    B->>R: br 0xffff_0000_4008_xxxx
    R->>R: sp alto, kmain, y a olvidar<br/>que existen las físicas
```

## 4.4 Dos allocators, dos preguntas distintas

**¿Qué marcos de 4 KB están libres?** —
[`kernel/src/mm/frames.rs`](https://github.com/kellermanrivero/virtuos), el
*frame allocator*: un bitmap (1 bit por marco, 32 KB gobiernan 1 GB). Al
arrancar, reserva lo que ya está ocupado: la imagen del kernel (símbolos del
linker), el DTB, el initrd futuro. De aquí saldrán las tablas de páginas de
los agentes, sus pilas, los buffers DMA.

**¿Dónde pongo este `Vec` de 56 bytes?** —
[`kernel/src/mm/list_alloc.rs`](https://github.com/kellermanrivero/virtuos),
el *heap*: una lista enlazada de huecos libres **cuyos nodos viven dentro de
los propios huecos** (memoria libre describiéndose a sí misma — cero
metadatos aparte). `alloc` busca first-fit y parte el hueco; `dealloc`
reinserta ordenado por dirección y **fusiona** con los vecinos para que el
heap no muera de fragmentación. Detrás de un `SpinLock` y la interfaz
`GlobalAlloc`, esto enciende `extern crate alloc`: el kernel ya habla `Vec`,
`Box` y `String` como cualquier programa Rust.

El spinlock ([`kernel/src/sync.rs`](https://github.com/kellermanrivero/virtuos))
esconde su propia lección de un solo core: **enmascara IRQs mientras se
sostiene**. Si el timer interrumpiera a `kmain` con el heap bloqueado y su
handler quisiera asignar memoria, giraría eternamente esperando un lock que
solo puede soltar el código al que está interrumpiendo.

Ambos allocators son lógica pura: 8 tests en el host (`make test`) cubren
dobles liberaciones, fusión de huecos, alineaciones de 8 a 4096 y un
torture-test de 200 asignaciones mezcladas.

## 4.5 Pruébalo

```sh
$ make test && make run
```

```text
[kernel] MMU activo; kernel en la mitad alta (0xffff00004008208c)
[kernel] marcos físicos: 130667 libres de 131072 (512 MB gestionados)
[kernel] heap del kernel operativo (vec[1023]=1046529, box=0xc0ffee, libres 8183 KB)
```

Fíjate en la dirección de `kmain`: empieza por `0xffff`. Y las cuentas
cuadran: 131072 marcos menos el kernel, el DTB y el bitmap dan 130667; el
heap de 8 MB pierde 9 KB entre la prueba de humo y el redondeo de la lista.

> **Para experimentar:** lee la dirección `0x0` con `read_volatile` — con el
> mapa idéntico de TTBR0 todavía vivo, *funciona* (es la flash). Esa puerta
> abierta se cerrará en el próximo capítulo, cuando TTBR0 pase a ser
> propiedad de los agentes. Prueba también a leer una VA inventada
> (`0xdead_0000_0000`) y mira al handler del capítulo 3 diagnosticarla.

Tenemos aislamiento por hardware, marcos y heap. Ya podemos fabricar
habitantes: el próximo capítulo crea los **agentes** y los pone a correr en
EL0, cada uno en su espacio de direcciones.
