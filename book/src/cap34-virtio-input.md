# Capítulo 34 — virtio-input: el dispositivo que habla primero

Todos los drivers del libro hasta hoy comparten una forma: el software
pide, el hardware contesta. El blk recibe "léeme el sector 7" y
contesta con 512 bytes; el rng recibe "dame azar" y lo da. El teclado
rompe el molde: **nadie le pide nada**. Un humano pulsa una tecla
cuando le da la gana, y el dispositivo necesita contarlo *ya*. Este
capítulo trae el segundo driver de la temporada virtio — y con él, la
forma invertida: el driver que escucha.

## 34.1 Buffers aparcados: el receive del hardware

¿Cómo habla primero un dispositivo virtio, si todo en virtio son
buffers que el driver publica? Con el truco de la cola de eventos: el
driver deja **todos sus buffers vacíos aparcados** en la virtqueue
desde el minuto uno, y el dispositivo los va llenando — uno por evento
— cuando tiene algo que decir.

```rust
// Sembrar la cola: TODOS los buffers aparcados desde el minuto
// uno. El teclado no espera a que se lo pidan.
for i in 0..QSIZE {
    inp.post(i as u16, dma_pa);
}
```

Si esta forma te suena, es porque el libro entero está construido
sobre ella: es un `receive` bloqueante, pero en la frontera del
hardware. El agente input aparca buffers en el dispositivo
exactamente igual que un agente aparca su ejecución en el mailbox.
Virtio y el modelo de actores convergen en el mismo diseño porque
resuelven el mismo problema: esperar sin quemar CPU a un interlocutor
impredecible.

Cada evento son 8 bytes con vocabulario **evdev** — el mismo que Linux
usa desde 1999: `{type: u16, code: u16, value: u32}`. Una pulsación de
la tecla A es `{EV_KEY, KEY_A=30, 1}`; soltarla, `{EV_KEY, 30, 0}`; y
entre medias el dispositivo envía `{EV_SYN, 0, 0}` — la puntuación que
separa gestos completos. No inventamos un formato propio: cuando un
vocabulario lleva 25 años funcionando, adoptarlo *es* el buen diseño.

## 34.2 El dispositivo bilingüe

virtio-input no existía en los tiempos del transporte legacy: la
especificación lo declara *modern-only*. Y sin embargo, el QEMU de tu
Mac lo expone por virtio-mmio legacy (versión 1), porque su transporte
mmio nace con `force-legacy=true` y dobla la regla. ¿Qué hace un
driver honesto? Hablar los dos dialectos:

- **v1 (legacy)**: la liturgia del cap. 10 — `GUEST_PAGE_SIZE`,
  `QUEUE_ALIGN`, `QUEUE_PFN` y el layout de página fija.
- **v2 (modern)**: negociación de features de verdad (`VERSION_1`,
  bit 32, con `FEATURES_OK` verificado) y las direcciones de los tres
  anillos escritas por separado (`QUEUE_DESC/AVAIL/USED` + `QUEUE_READY`).

El init pregunta `VERSION` y elige camino. En el arranque se delata:

```
[input] QEMU Virtio Keyboard (legacy)
```

Ese nombre, por cierto, sale de la config del dispositivo — virtio-input
es el único que se interroga con un par `select/subsel` (select=1 =
"dime tu nombre"). Los capítulos 35 y 36 heredarán este driver
bilingüe: la lección se paga una vez.

## 34.3 El viaje de una tecla

```mermaid
sequenceDiagram
    participant H as humano/monitor QEMU
    participant Q as QEMU
    participant I as agente input
    participant K as keys (musl)
    K->>I: INPUT_NEXT (syscall nativa, como actors)
    Note over I: sin eventos: cliente APARCADO
    H->>Q: sendkey a
    Q->>I: llena un buffer aparcado + IRQ
    I->>I: drain: cosechar used, reponer buffer
    I-->>K: INPUT_EV_R {EV_KEY, 30, 1}
    K->>K: imprime "KEY_A pulsada"
```

Las dos puntas del diagrama merecen mirada:

- **El cliente también aparca.** `INPUT_NEXT` sin eventos pendientes no
  contesta error: el agente guarda `(from, corr)` y responde cuando
  haya tecla. La espera bloqueante del cliente y los buffers aparcados
  del dispositivo son el mismo patrón, un piso más arriba.
- **keys(1) es un binario musl** que habla con el slot 14 por las
  syscalls nativas, como `actors` (cap. 11). Un proceso POSIX también
  es un agente — a estas alturas ya no sorprende, pero que un programa
  C lea el teclado virtio sin que el kernel tenga un driver de teclado
  debería seguir sorprendiendo.

Y la cicatriz del cap. 17 patrulla también aquí: antes de aparcar a un
cliente, `drain()` — por si la notificación de un evento se fundió con
otra mientras estábamos ocupados. El anillo se mira SIEMPRE antes de
dormir.

## 34.4 Confesiones

Dos, pequeñas. Primera: estos eventos vienen del teclado *virtio* — la
ventana gráfica de QEMU o su monitor con `sendkey` — no de la consola
serie por la que tecleas al shell; hasta que el cap. 35 traiga una
pantalla, el teclado habla solo para quien lo escuche con `keys`.
Segunda: el protocolo aparca **un** cliente; si llega otro, el nuevo
gana (el viejo probablemente murió con ^C). Un multiplexor de eventos
— el /dev/input de verdad — es un ejercicio de VFS, no de driver, y el
lector del cap. 13 ya tiene las piezas.

## 34.5 Pruébalo

```sh
K$ keys 6              ← y en el monitor de QEMU (Ctrl-A c): sendkey a
escuchando el teclado virtio (6 eventos EV_KEY)...
EV_KEY KEY_A     code=30  pulsada
EV_KEY KEY_A     code=30  soltada
EV_KEY KEY_B     code=48  pulsada
...
```

Seis eventos, tres teclas, cero líneas de kernel: el inventario del
cap. 33 se repite — un sondeo del device id 18, una línea de
manifiesto, y todo lo demás en `agents/input/`. Dos drivers en dos
capítulos. La tesis ya no es tesis: es rutina.
