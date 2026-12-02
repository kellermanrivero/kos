# Capítulo 6 — El paso de mensajes

Si este libro tuviera que reducirse a un capítulo, sería este. Todo lo
anterior (arranque, MMU, agentes) existe para poder construirlo; todo lo
posterior (drivers, archivos, POSIX, el shell) es gente usándolo. El
**mailbox** es el corazón de K OS: a partir de aquí, *todo* lo que pase en
el sistema — teclear una letra, leer un archivo, crear un proceso — será un
mensaje de 64 bytes viajando de un buzón a otro.

## 6.1 El mensaje: 64 bytes, ni uno más

```rust
#[repr(C)]
pub struct Message {
    pub from: u32,      // remitente — lo escribe el KERNEL, no tú
    pub tag: u32,       // qué clase de mensaje es (convención del protocolo)
    pub corr: u64,      // correlación petición ↔ respuesta
    pub data: [u64; 6], // la carga: 48 bytes
}
```

([`kos-abi/src/lib.rs`](https://github.com/kellermanrivero/virtuos) — el
*crate compartido*: lo compilan el kernel, que implementa, y los agentes,
que invocan. El contrato en un solo lugar, verificado por el compilador de
ambos lados — hasta el tamaño: `assert!(size_of::<Message>() == 64)` en
tiempo de compilación.)

¿Por qué tamaño fijo, y tan pequeño? Porque cambia la complejidad de todo.
Copiar 64 bytes es un puñado de instrucciones; encolarlos no fragmenta nada;
el peor caso de memoria por buzón es `64 × capacidad`, conocido desde el
diseño. MINIX tomó la misma decisión hace cuarenta años y L4 la llevó al
extremo (mensajes en registros). ¿Y los datos grandes — el contenido de un
archivo? No viajan en mensajes: viajarán por `vircopy` (capítulo 8), copias
entre dominios arbitradas por el kernel. Mensajes para *coordinar*, copias
para *mover*: separar control y datos es el patrón.

El campo más importante es el más aburrido: **`from` lo firma el kernel**.
Un agente puede mentir en el tag, en los datos, en todo — menos en quién es.
Sobre esa única verdad se construirá toda la seguridad del sistema (el VFS
cree a `from`, no a lo que el mensaje diga).

## 6.2 La semántica: asíncrono con backpressure

Las dos llamadas nativas ([`kernel/src/ipc.rs`](https://github.com/kellermanrivero/virtuos)):

- **`send(dst, &msg)`** — *asíncrono*: copia el mensaje al buzón del destino
  y sigue corriendo. Como el `!` de Erlang. Solo se detiene si el buzón está
  **lleno** (32 mensajes): entonces el remitente se duerme
  (`SendBlocked(dst)`) hasta que haya hueco. Eso es *backpressure*: un
  productor desbocado acaba frenado al ritmo del consumidor, y no existe el
  "se me llenó la RAM de mensajes".
- **`receive(filtro, &mut buf)`** — *bloqueante*: duerme
  (`RecvBlocked(filtro)`) hasta que llegue algo. El filtro acepta a
  cualquiera (`ANY`) o a un remitente concreto — el ingrediente que vuelve
  trivial el patrón petición/respuesta.

```mermaid
sequenceDiagram
    participant P as ping (EL0)
    participant K as kernel
    participant Q as pong (EL0)
    P->>K: send(pong, {data:[n]})
    Note over K: copia 64 B al buzón de pong<br/>pong dormía → Ready
    K-->>P: 0 (sin esperar nada)
    P->>K: receive(ANY, &buf)
    Note over K: buzón de ping vacío →<br/>RecvBlocked, schedule()
    K->>Q: despierta dentro de SU receive()
    Q->>K: send(ping, {data:[n+1]}) · receive(ANY)
    Note over K: ping → Ready; pong se duerme
    K->>P: despierta: buf = {from: pong, data:[n+1]}
```

La pieza sutil está en **cómo** se entrega: el kernel no escribe en la
memoria del dormido desde el contexto de otro. `send` solo encola y marca
`Ready`; el receptor, *cuando vuelve a correr*, se encuentra el mensaje y se
lo copia él mismo a su buffer, desde su propio contexto de syscall. "Despierta
y recomprueba" — menos eficiente que la entrega directa, inmune a toda una
familia de condiciones de carrera.

## 6.3 Interrupciones como mensajes

La idea que une el capítulo 3 con la arquitectura de agentes: **una IRQ es
una carta del hardware**. Los drivers de K OS vivirán en EL0, y no pueden
tener un handler de interrupciones — pero no lo necesitan:

1. El driver llama `irq_subscribe(33)`: el kernel anota "la línea 33 es de
   este agente" y la habilita en el GIC.
2. Cuando la UART dispara, el handler del kernel (capítulo 3) no sabe de
   UARTs: busca al dueño, **enmascara la línea** y enciende un bit en su
   palabra de notificaciones. Si el dueño dormía en `receive`, despierta.
3. El driver recibe un `Message` sintético — `from = FROM_KERNEL`,
   `tag = TAG_NOTIFY`, `data[0]` = bits — atiende su dispositivo y reabre la
   línea con `irq_ack(33)`.

Dos detalles que esconden años de cicatrices ajenas:

- Las notificaciones **no se encolan: se funden con OR**. Mil IRQs mientras
  duermes = un bit encendido. No se pierde información útil (la UART es la
  misma), y el kernel nunca gasta memoria por muchas interrupciones que
  lleguen. Erlang encola; los kernels no pueden permitírselo — es la
  diferencia entre un mailbox y una *notification* de MINIX 3, y copiamos a
  MINIX a conciencia.
- **Enmascarar hasta el ack** no es cortesía: una IRQ *level-triggered*
  reinterrumpiría en bucle infinito antes de que el agente llegara a correr
  siquiera. El par subscribe/ack convierte "atender el dispositivo" en una
  transacción.

## 6.4 Bloquear es planificar

Obsérvese qué desapareció: en el ping-pong no hay `sleep`, no hay espera
activa, no hay "polling". Cuando un agente no tiene nada que hacer, está
`RecvBlocked` y **no consume CPU**; cuando el mensaje llega, corre. El
planificador del capítulo 5 ganó dos estados nuevos
(`RecvBlocked`/`SendBlocked`) y una regla: el idle (slot 0) solo entra
cuando no queda *nadie* listo.

> Esa regla también tiene cicatriz propia: la primera versión trataba al
> idle como un agente más en el round-robin. Resultado: cada vez que ping
> bloqueaba, el escaneo circular llegaba al idle *antes* que a pong, y el
> idle hacía `wfi` — dormir la CPU **hasta el próximo tick del timer**. El
> ping-pong funcionaba... a 100 mensajes por segundo, clavados. La moraleja
> vale un marco: *cuando un sistema de mensajes va lento, mira primero al
> planificador*.

Con la regla correcta, los números en QEMU sobre un portátil corriente:
**~64 000 ida-y-vueltas por segundo** — cuatro syscalls y dos cambios de
dominio cada una. Es el "impuesto microkernel" del capítulo 0, medido: real,
y perfectamente pagable.

## 6.5 Pruébalo

```sh
$ make run
```

```text
[kernel] agentes ping=2 y pong=1 creados; un punto = 16384 ida-y-vueltas

...................................
```

Cada punto son 16 384 viajes completos ping→pong→ping. Los dos conversadores
son ensamblador EL0 de veinte líneas (al final de
[`kernel/src/task.rs`](https://github.com/kellermanrivero/virtuos)): pong es
el eco (+1), ping cuenta y puntúa.

> **Para experimentar:** quita el filtro... no, mejor: cambia la capacidad
> `MBOX_CAP` a 1 y mide — ¿cambia algo en un RPC estricto? (No: nunca hay
> más de un mensaje en vuelo. El backpressure solo muerde a productores
> desatados.) Luego haz a pong *lento* (añádele el bucle de pausa de la
> demo del cap. 5) y pon a ping a enviar sin esperar respuesta: verás a
> ping dormirse en `SendBlocked` cuando el buzón se llene.

El sistema ya tiene corazón. Lo que falta es sociedad: agentes de verdad —
compilados aparte, cargados desde un boot image, con nombres conocidos — y
el primer programa POSIX que, sin saberlo, les hable. Eso es el próximo
capítulo.
