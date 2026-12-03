# Capítulo 15 — Grants: el control por mensajes, los datos por su cuenta

Desde el capítulo 6, el libro arrastra una confesión repetida: los datos
viajan en trozos de 32 bytes, "menos eficiente que una copia entre
dominios, imposible de hacer mal". Era verdad y era deuda. Un `read()`
de 200 KB costaba **6.500 viajes de ida y vuelta** entre dominios. Hoy
se paga la deuda con la idea que MINIX 3 convirtió en doctrina: separar
el **plano de control** del **plano de datos**.

## 15.1 La idea: no agrandar el mensaje — apartarlo

La tentación obvia es agrandar el mensaje. Es la tentación equivocada:
un mensaje grande hay que copiarlo a un buzón, y un buzón de mensajes
grandes es memoria del kernel secuestrada por cada agente. La solución
de MINIX es más fina: el mensaje sigue siendo pequeño y solo lleva la
*orden* ("léeme 200 KB"); los datos cruzan los dominios en UNA copia
directa, autorizada por un **grant**:

> *"El agente N puede leer (o escribir) este rango de MI memoria."*

El grant vive en una tablita por agente dentro del kernel. Cuando el
agente de disco pide copiar (`gcopy`), el kernel verifica el permiso y
mueve los bytes de un dominio al otro — sin pasar por ningún buzón.
Cuatro syscalls nativas: `grant`, `grant_forward`, `grant_revoke`,
`gcopy` ([`kernel/src/grant.rs`](https://github.com/kellermanrivero/virtuos)).

## 15.2 La cadena: grants que se delegan

La sutileza que hace interesante el diseño: el proceso otorgó su buffer
**al VFS** — pero quien de verdad toca los bytes está dos o tres saltos
más allá. Por eso los grants se **reexportan** (`grant_forward`): quien
recibió un grant puede ceder una ventana acotada de él al siguiente
eslabón de la cadena de servicio.

```mermaid
flowchart LR
    P["proceso<br/>buffer de read()"] -->|"grant G1<br/>(peer: VFS)"| V["VFS"]
    V -->|"forward G2 = ventana de G1<br/>(peer: ext2)"| E["ext2"]
    E -->|"forward G3 = ventana de G2<br/>(peer: blk)"| B["blk"]
    B ==>|"gcopy: sectores del DMA<br/>DIRECTO al buffer de P"| P
```

En cada `gcopy`, el kernel recorre la cadena entera y exige tres cosas
de cada eslabón: que exista, que esté dirigido a quien lo está usando, y
que la ventana quepa dentro de la anterior. El driver de disco escribe
los sectores **directamente en el buffer del proceso original**, a tres
dominios de distancia — y no puede tocar ni un byte fuera del rango que
la cadena le acota. Capacidades en miniatura: el grant ES el permiso.

## 15.3 Los caminos, uno a uno

- **El puente** (cap. 7) estrena umbral: por debajo de 256 bytes, el
  confeti de 32 de siempre; por encima, monta un grant, manda `READ_BIG`
  y lo revoca al volver. Si el fd no habla "grande" (la consola, que es
  línea a línea), el VFS responde `-ENOSYS` y el puente cae al camino
  pequeño sin drama.
- **ramfs**: el caso perfecto — su "disco" es el initramfs mapeado en su
  dominio, así que `FREAD_BIG` es un único `gcopy` desde su propia
  ventana. Cero copias intermedias.
- **ext2 → blk**: ext2 NO toca los datos. Reexporta el grant al driver y
  le va pidiendo los tramos de disco de cada bloque (`BLK_READ_BIG`,
  con el offset dentro del grant); blk copia sector a sector desde su
  buffer DMA. Los agujeros del archivo se rellenan con ceros.
- **Tuberías**: el VFS copia hasta 1 KB por mensaje con `gcopy` en los
  dos sentidos (antes: 32 bytes). Si el tubo está lleno o vacío,
  `-EAGAIN`: el puente hace UN trozo pequeño — que sabe aparcar — y
  reintenta en grande.

## 15.4 La seguridad: por qué esto no es un agujero

Vale la pena detenerse: acabamos de dejar que un driver escriba en la
memoria de un proceso cualquiera. ¿No rompe eso todo el aislamiento del
libro? No — y el porqué es el corazón del capítulo:

1. El rango lo eligió el DUEÑO de la memoria (el puente, con el buffer
   exacto del `read()`). Nadie puede otorgar memoria ajena: `grant`
   opera sobre el dominio del que llama, y `from` lo firma el kernel.
2. Cada forward solo puede ACOTAR, nunca ampliar: el kernel comprueba
   `off + len ≤ len del eslabón anterior` en cada salto.
3. La copia la hace el kernel (`gcopy`), con el rango verificado contra
   la cadena completa y las tablas de páginas del destino (`try_write`:
   si el rango no está mapeado, `-EFAULT` y a casa).
4. Y todo es revocable: el puente revoca al volver de cada syscall; un
   grant de un agente muerto se desvanece con su slot.

## 15.5 Pruébalo (y mídelo)

`bench` lee un archivo entero y reporta; el segundo argumento fuerza
lecturas pequeñas — es decir, **el protocolo del capítulo 6**:

```sh
$ make run
K$ bench /etc/grande.txt 128     ← el camino viejo (32 bytes/mensaje)
bench: 207000 bytes en 339 ms (595 KB/s)
K$ bench /etc/grande.txt         ← el camino nuevo (grants)
bench: 207000 bytes en 1 ms (202148 KB/s)
K$ bench /disk/grande.txt
bench: 202500 bytes en 32 ms (6179 KB/s)
K$ cat /disk/grande.txt | wc
   4500   36000  202500
```

**De 339 ms a 1 ms — 340 veces** — midiendo ambos caminos en el mismo
sistema, el mismo día. El disco queda en ~6 MB/s (cada bloque de 1 KB
sigue costando sus virtqueues), y el `wc` da la cifra exacta: los bytes
que cruzan la cadena de grants son los mismos, solo que ya no van en
confeti. La lección del capítulo, en una frase: *en un sistema de paso
de mensajes, los mensajes llevan órdenes; los datos van por detrás, con
permiso firmado*.
