# Capítulo 2 — El árbol de dispositivos

En el capítulo 1 el kernel *suponía* el hardware: la UART "está" en
`0x0900_0000` porque lo dice una constante. Eso funciona hasta que no
funciona. La forma civilizada de descubrir la máquina es preguntárselo a
quien la construyó: el **Device Tree**.

## 2.1 El problema: el hardware no se autodescribe

En un PC, el firmware (ACPI) enumera los dispositivos. En el mundo ARM
embebido, históricamente, cada placa era un `#define` distinto compilado
dentro del kernel — una pesadilla que Linux arrastró durante años. La
solución adoptada fue el **Device Tree**: una estructura de datos, separada
del kernel, que describe la máquina — qué CPUs hay, dónde está la RAM, qué
periféricos existen, en qué direcciones y con qué interrupciones.

Quien arranca el kernel (QEMU, U-Boot) le entrega el árbol ya **aplanado** y
compilado a binario: el **DTB** (*Device Tree Blob*), también llamado FDT
(*Flattened Device Tree*). Por eso el protocolo de arranque del capítulo 1
nos dejó su dirección en `x0`: es el primer regalo que recibe un kernel.

Conceptualmente es un árbol de nodos con propiedades:

```text
/ {
    #address-cells = <2>;
    #size-cells = <2>;
    memory@40000000 {
        device_type = "memory";
        reg = <0x0 0x40000000  0x0 0x20000000>;   // base 1GB... tamaño 512MB
    };
    pl011@9000000 {
        compatible = "arm,pl011", "arm,primecell";
        reg = <0x0 0x9000000  0x0 0x1000>;
        interrupts = <0 1 4>;                     // SPI 1 → IRQ 33
    };
    virtio_mmio@a000000 { compatible = "virtio,mmio"; ... };
    ...
}
```

Tres convenciones hacen todo el trabajo:

- **`compatible`** — una lista de cadenas, de más específica a más genérica,
  que identifica *qué es* el dispositivo. Los drivers buscan por aquí, no por
  nombre de nodo.
- **`reg`** — pares (dirección, tamaño) de las regiones MMIO. Cuántas celdas
  de 32 bits ocupa cada dirección y cada tamaño lo dictan `#address-cells` y
  `#size-cells`... **del nodo padre**. En la `virt`, 2 y 2: direcciones y
  tamaños de 64 bits.
- **`interrupts`** — para el GIC, tripletas (tipo, número, flags). Tipo 0 es
  SPI (interrupción compartida: número + 32), tipo 1 es PPI (privada del
  core: número + 16). El porqué de esos offsets, en el capítulo 3.

## 2.2 El formato binario

El DTB es compacto y endiablamente simple. Cuatro bloques:

```mermaid
flowchart LR
    H["<b>header</b><br/>magic 0xd00dfeed<br/>totalsize, versión,<br/>offsets de los bloques"]
    R["<b>mem. reservation</b><br/>pares (addr, size)<br/>terminados en 0,0"]
    S["<b>struct block</b><br/>el árbol, como<br/>secuencia de tokens"]
    T["<b>strings block</b><br/>nombres de propiedad,<br/>deduplicados"]
    H --> R --> S --> T
```

El **struct block** es una cinta de tokens de 32 bits que se lee de corrido:

| Token | Valor | Qué sigue |
|---|---|---|
| `FDT_BEGIN_NODE` | 1 | el nombre del nodo (cadena NUL, alineada a 4) |
| `FDT_END_NODE` | 2 | nada; cierra el nodo actual |
| `FDT_PROP` | 3 | `len`, `nameoff` (offset en strings), y `len` bytes de valor |
| `FDT_NOP` | 4 | nada; relleno |
| `FDT_END` | 9 | fin del árbol |

Y una regla que simplifica la vida del parser: **las propiedades de un nodo
van siempre antes que sus hijos**.

Todo valor multi-byte es **big-endian** (herencia de Open Firmware y los
PowerPC), y nuestra CPU es little-endian. Aquí el Stage0 en C cometió un
pecado instructivo: "arreglaba" el endianness **sobrescribiendo el blob**.
Funcionaba una vez — y el árbol quedaba corrupto para cualquier segunda
pasada, además de romper la regla de oro: *el DTB no es tuyo; te lo han
prestado*. La versión Rust convierte al leer (`u32::from_be_bytes`) y el tipo
del parser lo garantiza: dentro solo hay `&'a [u8]`, un préstamo inmutable.
No es disciplina: es el sistema de tipos.

## 2.3 El código: un parser sin heap

[`kernel/src/fdt/mod.rs`](https://github.com/kellermanrivero/virtuos) son
~300 líneas con una restricción autoimpuesta: **cero asignaciones**. Todavía
no existe un allocator (capítulo 4), así que todo son slices prestados del
blob y los iteradores perezosos de Rust:

```rust
pub struct Fdt<'a> { data: &'a [u8], /* offsets del header */ }

impl<'a> Fdt<'a> {
    pub fn nodes(&self) -> NodeIter<'a>;          // DFS de todo el árbol
    pub fn reserved_regions(&self) -> impl Iterator<Item = (u64, u64)>;
}

pub struct Node<'a> { pub name: &'a str, pub depth: usize, ... }

impl<'a> Node<'a> {
    pub fn properties(&self) -> PropIter<'a>;
    pub fn prop(&self, name: &str) -> Option<Prop<'a>>;
    pub fn is_compatible(&self, what: &str) -> bool;
}
```

`NodeIter` es el corazón: avanza por la cinta de tokens manteniendo solo dos
números (posición y profundidad). Encontrar la memoria es, literalmente:

```rust
let mem = fdt.nodes().find(|n| n.base_name() == "memory")?;
let (base, size) = mem.prop("reg")?.reg_entries(2, 2).next()?;
```

Encima, [`kernel/src/hw.rs`](https://github.com/kellermanrivero/virtuos)
hace una única pasada y llena el inventario `Hardware`: RAM, UART (por
`compatible = "arm,pl011"`), las dos bases del GIC, la IRQ del timer, los 32
slots virtio-mmio, y el nodo `/chosen` (donde QEMU anotará el initramfs y la
línea de comandos — los necesitaremos en el capítulo 7).

### Probado en el host, ejecutado en la máquina

El parser no toca hardware: es una función de `&[u8]` a datos. Eso lo hace
**testeable en tu Mac/PC**: `kernel/testdata/virt.dtb` es el árbol real de la
máquina (volcado con `qemu -M virt,dumpdtb=...`), y `make test` comprueba en
milisegundos que encontramos la RAM en `0x4000_0000`, la UART en
`0x0900_0000` con IRQ 33, 32 slots virtio... El mismo código, compilado
`no_std`, corre luego dentro del kernel. Esta doble diana — *lógica pura
testeada en el host, efectos solo en los bordes* — será el patrón de todos
los módulos que podamos (cpio, ext2, allocators).

## 2.4 Una emboscada: alineación con el MMU apagado

Este capítulo escondía la lección de bajo nivel más traicionera hasta ahora.
La primera versión del parser **pasaba todos los tests en el host y colgaba
la máquina** sin decir palabra.

¿Por qué? Con el MMU apagado, AArch64 trata *toda* la memoria como **Device
memory**, y a la memoria Device se le exige alineación estricta: un load de 4
bytes en dirección impar **aborta**. Y aunque tu código Rust solo lea bytes,
el optimizador de LLVM fusiona lecturas, vectoriza bucles con NEON, y genera
alegremente accesos desalineados — legales sobre RAM normal, fatales aquí. Al
no tener aún tabla de vectores (capítulo 3), el abort saltaba a la nada y la
máquina moría en silencio.

La solución tiene dos piezas, en `.cargo/config.toml` y el Makefile:

1. Target **`aarch64-unknown-none-softfloat`**: prohíbe FP/NEON en el kernel.
   (Regla general de kernels: el kernel no usa registros vectoriales, para no
   tener que salvarlos/restaurarlos en cada trap.)
2. **`-C target-feature=+strict-align`**: le dice a LLVM que este hardware no
   tolera accesos desalineados, y genera código byte a byte donde haga falta.

El Stage0 en C hacía lo propio con `-mgeneral-regs-only`. Cuando el MMU
arranque (capítulo 4) y la RAM sea *Normal memory*, la restricción de
alineación desaparecerá — pero softfloat se queda para siempre.

## 2.5 Pruébalo

```sh
$ make test        # el parser, contra el DTB real, en tu host
$ make run
```

```text
[kernel] DTB en 0x48000000
[kernel] inventario de hardware (según el Device Tree):
[kernel]   RAM    0x40000000 + 512 MB
[kernel]   UART   0x9000000 (irq 33)
[kernel]   GICD   0x8000000  GICC 0x8010000
[kernel]   timer  irq 30
[kernel]   virtio 32 slots mmio, el primero en 0xa000000
```

> **Para experimentar:** arranca con `-m 1G` en `scripts/run-qemu.sh` y mira
> el inventario cambiar sin recompilar nada — esa es la gracia del Device
> Tree. Vuelca el árbol a texto con
> `qemu-system-aarch64 -M virt,dumpdtb=/tmp/v.dtb ... && dtc -I dtb /tmp/v.dtb`
> si tienes `dtc` instalado.

Ya sabemos *dónde* está todo. Lo siguiente es conseguir que el hardware nos
*interrumpa*: tabla de vectores, GIC y el timer — el metrónomo del futuro
planificador.
