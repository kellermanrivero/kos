# Capítulo 33 — virtio-rng: el driver de una tarde

Este capítulo abre una temporada nueva: recorrer el catálogo VirtIO que
nos falta (rng, input, gpu, 9p) para demostrar en vivo la tesis que el
cap. 32 dejó armada — que añadir un driver a K OS ya no toca el kernel.
Y se abre por el dispositivo más pequeño del catálogo entero, el que
cualquier lector debería escribir como su primer driver: **virtio-rng**,
la fuente de entropía.

## 33.1 La deuda que nadie confesó en voz alta

Desde el cap. 5, el `AT_RANDOM` que musl exige en la pila inicial — 16
bytes que usa para el *stack canary* y las semillas de sus tablas hash —
salía del timer: el contador `cntpct_el0` y su negado, disfrazados de
azar. Y `getrandom(2)`, la syscall 278, ni existía: musl recibía ENOSYS
y se las apañaba. Para un sistema educativo era un atajo honesto; para
un capítulo sobre drivers, el gancho perfecto, porque QEMU lleva años
ofreciendo la solución en una línea:

```sh
-device virtio-rng-device
```

Ese dispositivo es un grifo: conecta el pozo de entropía del *host* (el
`/dev/urandom` de tu Mac) con una virtqueue del huésped.

## 33.2 El driver entero cabe en un párrafo

El protocolo de virtio-rng es la ausencia de protocolo. No hay
cabeceras de comando (blk las tiene), no hay dos colas (net las tiene),
no hay negociación de features que nos importe. Hay **una cola**, y la
transacción es: *pon un buffer vacío marcado device-writable; el host
te lo devuelve lleno*.

```rust
// UN descriptor: el buffer, device-writable. Eso es todo el driver.
dma_write::<u64>(OFF_DESC, self.dma_pa + OFF_DATA);
dma_write::<u32>(OFF_DESC + 8, n as u32);
dma_write::<u16>(OFF_DESC + 12, 2); // WRITE: lo llena el dispositivo
dma_write::<u16>(OFF_DESC + 14, 0);
```

Compáralo con los tres descriptores encadenados del blk (cabecera →
datos → status, cap. 10): aquí el primero y el tercero no existen. El
elemento *used* trae la única metadata que hay — cuántos bytes escribió
el host de verdad, porque un pozo de entropía no promete caudal.

El resto del agente es la liturgia virtio-mmio de siempre (reset, ACK,
DRIVER, PFN de la cola, DRIVER_OK) y el bucle `receive → fill →
reply`. Y en la espera del anillo, fíjate en el detalle heredado:

```rust
while dma_read::<u16>(OFF_USED + 2) == self.last_used {
    // La regla del cap. 32: a la frontera del hardware no se va
    // sin despertador. Si la IRQ se pierde, sondeo lento.
    user::timer_set(5);
    user::receive(FROM_KERNEL as u64, &mut msg);
}
```

La cicatriz del heisenbug del cap. 32 ya no es una anécdota: es
*doctrina*. Este driver nació con el cinturón puesto.

## 33.3 El viaje de un byte de azar

```mermaid
sequenceDiagram
    participant R as rand (musl)
    participant K as puente (kernel)
    participant RNG as agente rng
    participant Q as QEMU
    R->>K: getrandom(buf, 32) — svc 278
    K->>RNG: RNG_GET {n=32}
    RNG->>Q: descriptor WRITE en la requestq + notify
    Q->>Q: lee /dev/urandom del host
    Q-->>RNG: used: 32 bytes escritos + IRQ
    RNG-->>K: RNG_R {32 bytes inline}
    K-->>R: copy_to_user + return 32
```

El puente traduce la syscall en mensajes de 32 bytes por ronda (la
carga inline de un mensaje, cap. 6) — para los sorbos que pide musl,
sobra. Y nota lo que **no** hay: danza de cancelación. El rng nunca
aparca una petición — contesta en microsegundos — así que el puente usa
la espera cruda, sin EINTR. Saber cuándo *no* necesitas la maquinaria
del cap. 20 también es diseño.

De regalo, `AT_RANDOM` dejó de mentir: el `execve` del puente ahora
pide sus 16 bytes al agente rng antes de construir la pila musl (con el
timer de respaldo, para que un arranque sin el dispositivo siga
andando). Cada proceso de K OS estrena canarios de verdad.

## 33.4 La tesis, demostrada en miniatura

Haz el inventario de lo que tocó este capítulo. En el kernel: una
línea en el manifiesto, un sondeo del device id 4, y la *traducción*
de una syscall a un mensaje — ni un registro MMIO, ni una virtqueue,
ni un byte de protocolo del dispositivo. Todo eso vive en
`agents/rng/`, 160 líneas en EL0 que se pueden matar, reiniciar y
depurar como cualquier otro actor. El cap. 18 (§18.4) preguntaba si un
driver puede ser un actor; el cap. 33 contesta: un driver nuevo *es* un
`cargo new` y una línea de manifiesto.

## 33.5 Pruébalo

```sh
K$ rand
5704d346d21b40d99eb1a0f38733e871d0b794c47ae7dbe0aad7d4ead1ca329c
cdcb77bba7d619045b145e861998ab1ff85a76fd12168c026289fc2bd72e0163
K$ rand 3        ← tres líneas, todas distintas, o hay un bug
```

Cada línea son 32 bytes que viajaron: musl → svc 278 → puente →
RNG_GET → agente rng → virtqueue → QEMU → el pozo de entropía de tu
Mac → vuelta entera. Si dos ejecuciones imprimen lo mismo, enmarca la
captura: acabas de romper un generador de números aleatorios.
