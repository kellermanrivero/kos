# Capítulo 3 — Excepciones e interrupciones

Hasta ahora el kernel es un programa secuencial que nadie molesta. Un sistema
operativo es exactamente lo contrario: un programa hecho *de* molestias. Las
syscalls de los agentes, los faults, el timer que marca el compás, el disco
que termina una lectura — todo llega por el mismo mecanismo: la **excepción**.
Este capítulo construye esa puerta de entrada. Es, probablemente, el código
más delicado de todo el sistema — y cabe en dos archivos.

## 3.1 Qué es una excepción en AArch64

Una excepción es la CPU diciendo: *para lo que estás haciendo; hay algo más
urgente*. AArch64 las divide en:

- **Síncronas** — las causa la instrucción en curso: una syscall (`svc`), un
  acceso a memoria inválido (*data abort*), una instrucción ilegal. Son
  deterministas: repites el programa, vuelven a pasar.
- **IRQ** — asíncronas, las causa el hardware: el timer, la UART, un virtio.
- **FIQ** — IRQs "rápidas" de alta prioridad (no las usamos).
- **SError** — errores asíncronos del sistema de memoria: el autobús ardiendo.

Al dispararse una, la CPU hace *atómicamente*: guarda el PC en `ELR_EL1` y el
estado del procesador en `SPSR_EL1`, anota la causa en `ESR_EL1` (y la
dirección culpable en `FAR_EL1` si fue de memoria), enmascara interrupciones,
y salta a la **tabla de vectores**.

## 3.2 La tabla de vectores: 16 puertas

`VBAR_EL1` apunta a una tabla alineada a 2 KB con **16 entradas de 128
bytes**: 4 grupos × 4 tipos. El grupo lo decide *de dónde* venía la CPU:

```mermaid
flowchart TB
    subgraph tabla["__vectors (VBAR_EL1)"]
        direction TB
        g0["grupo 0 · EL1 con SP_EL0<br/><i>no lo usamos: pánico</i>"]
        g1["grupo 1 · EL1 con SP_EL1<br/><b>el kernel, interrumpido</b>"]
        g2["grupo 2 · EL0 AArch64<br/><b>agentes: syscalls, faults</b>"]
        g3["grupo 3 · EL0 AArch32<br/><i>no soportado: pánico</i>"]
    end
    g1 --> t1["sync · irq · fiq · serror"]
    g2 --> t2["sync · irq · fiq · serror"]
```

Detalle de artesanía en [`kernel/src/trap/vectors.s`](https://github.com/kellermanrivero/virtuos):
cada entrada mide 128 bytes, pero salvar el contexto completo ocupa más. Por
eso cada entrada es un único salto (`b stub`) y los cuerpos viven después de
la tabla. (La primera versión inline no cabía — el ensamblador no avisa: las
entradas simplemente quedan en offsets equivocados y el sistema muere de
formas creativas.)

## 3.3 El TrapFrame: fotografiar la CPU

Para que el interrumpido pueda continuar *como si nada*, hay que salvarlo
**todo**: x0–x30, su puntero de pila (`SP_EL0`), dónde iba (`ELR_EL1`) y su
estado (`SPSR_EL1`). El macro `kernel_entry` apila esos 272 bytes — el
**TrapFrame** — y `kernel_exit` los restaura y ejecuta `eret`:

```text
sp después de kernel_entry:
        ┌──────────────┐ +264  spsr_el1
        │  el estado   │ +256  elr_el1
        │  del         │ +248  sp_el0
        │  interrumpido│ +240  x30
        │              │ ...
        │              │ +0    x0
        └──────────────┘ ← sp = &TrapFrame
```

Del lado Rust ([`kernel/src/trap/mod.rs`](https://github.com/kellermanrivero/virtuos)),
ese mismo layout es un `#[repr(C)] struct TrapFrame` — el stub pone `x0 = sp`
y llama a `trap_handler(&mut TrapFrame, clase)`. **Esta estructura es un
contrato entre ensamblador y Rust**: si uno cambia, el otro también, y ningún
compilador te defenderá. Son las 30 líneas más peligrosas del proyecto.

Cuando lleguen los agentes (capítulo 5), este mismo TrapFrame será *el estado
guardado de un agente suspendido* — cambiar de agente será cambiar de
TrapFrame. Y una syscall (capítulo 7) será simplemente un TrapFrame cuyo `x0`
sobreescribimos con el valor de retorno antes del `eret`.

## 3.4 El GIC: el conserje de las interrupciones

Cien dispositivos y una sola línea IRQ en la CPU: alguien tiene que ordenar
la cola. En ARM es el **GIC** (*Generic Interrupt Controller*), y la virt
trae un GICv2 con dos mitades (bases descubiertas en el capítulo 2):

- **GICD, el distributor** (global): habilita cada línea, le da prioridad y
  decide a qué core va.
- **GICC, la cpu interface** (una por core): entrega la IRQ activa y recibe
  el acuse de terminación.

Los números de línea tienen zonas: 0–15 **SGI** (inter-core), 16–31 **PPI**
(privadas de cada core: el timer es la 30 = 16+14), 32+ **SPI** (compartidas:
la UART es la 33 = 32+1). Por eso el Device Tree codifica `<tipo número>` y
nosotros sumamos el offset.

El protocolo por interrupción es un pequeño rito de tres pasos:

```mermaid
sequenceDiagram
    participant D as dispositivo (timer)
    participant G as GIC
    participant C as CPU (handler)
    D->>G: línea 30 activa
    G->>C: señal IRQ → vector v_el1h_irq
    C->>G: leer GICC_IAR (ack) → "es la 30"
    C->>C: atender: rearmar timer, contar tick
    C->>G: escribir 30 en GICC_EOIR (fin)
```

Saltarse el `EOIR` significa no recibir ninguna interrupción nunca más — el
GIC sigue esperando educadamente a que termines la anterior.
[`kernel/src/gic.rs`](https://github.com/kellermanrivero/virtuos) encapsula
el rito en tres funciones: `enable(irq)`, `ack() -> Option<u32>`, `eoi(irq)`.

## 3.5 El timer: el pulso del sistema

El *generic timer* de AArch64 no es un periférico externo: vive dentro de la
CPU, como registros de sistema. `CNTFRQ_EL0` dice su frecuencia (62.5 MHz en
QEMU), `CNTP_TVAL_EL0` es una cuenta atrás, y al llegar a cero dispara la
PPI 14. [`kernel/src/timer.rs`](https://github.com/kellermanrivero/virtuos)
lo programa a **100 Hz**: cada 10 ms, un tick. Hoy el tick solo cuenta
segundos de uptime; en el capítulo 5 será la señal de *expropiación*
(preemption) — el momento en que el planificador puede quitarle la CPU a un
agente que lleva demasiado tiempo hablando.

Nótese el orden de encendido en `kmain`, que no es casual: primero la tabla
de vectores (`trap::init`), luego el GIC, luego habilitar la línea 30, luego
armar el timer, y **al final** `msr daifclr, #2` — desenmascarar IRQs. Abrir
la puerta antes de tener la casa lista es la receta del reinicio misterioso.

## 3.6 Pruébalo

```sh
$ make run
```

```text
[kernel] interrupciones activas; timer a 100 Hz
[kernel] tick: 1 s de uptime
[kernel] tick: 2 s de uptime
```

Y el camino triste, que ya no es silencioso. Inserta en `kmain`:

```rust
unsafe { core::ptr::read_volatile(0x7000_0000 as *const u64) };
```

```text
[kernel] *** EXCEPCIÓN SÍNCRONA desde EL1 ***
[kernel] ESR  = 0x0000000096000010  EC=0x25 (data abort (EL1))
[kernel] FAR  = 0x0000000070000000  (dirección que falló, si aplica)
[kernel] ELR  = 0x000000004008363c  (instrucción culpable)
```

Compara con el capítulo 2, cuando un abort era una máquina congelada sin una
palabra. La diferencia entre depurar a ciegas y leer el diagnóstico es esta
tabla de 16 puertas.

> **Para experimentar:** baja `HZ` a 1 y sube a 1000 — observa el coste.
> Habilita también la IRQ 33 (UART) con `gic::enable(hw.uart_irq)` y teclea
> en la consola: verás "IRQ 33 sin dueño" — ese "dueño" será el agente tty
> del capítulo 7.

Tenemos interrupciones; nos falta memoria. El próximo capítulo enciende el
MMU, construye el allocator de marcos y le da al kernel un heap de verdad.
