# Capítulo 23 — Actores inmortales: monitores y el almacén de disco

El capítulo 18 dejó dos huecos confesados: los `monitor` de Erlang
(enterarse de una muerte sin morir) y el sueño Orleans de un almacén
**externo al silo**. Hoy se cierran ambos — y el segundo convierte una
frase de marketing en una demostración de laboratorio: un actor que
sobrevive al apagado de la máquina.

## 23.1 Monitor: el link sin la parte dramática

El link del cap. 18 es un pacto de sangre: si caes tú, caigo yo. El
**monitor** es su versión civilizada y direccional: *cuando el objetivo
caiga, YO me entero — y sigo con mi vida*. En Erlang llega como un
mensaje `DOWN`; nuestros actores ligeros no tienen buzón propio
(confesado desde el 11.5), así que la noticia degenera en lo esencial:
un contador de eventos presenciados, visible en el censo.

```text
K$ actors monitor count-a boom-x
K$ actors call boom-x 1          (×3: la tercera explota)
[silo] actor estrellado; reiniciado
[silo] monitor avisado: presencio una caida
K$ actors list
actor        estado       msgs reinicios eventos
count-a      activo          1         0       1   ← se enteró...
boom-x       activo          3         1       0
```

`count-a` tiene su estado intacto y cero reinicios: supo de la muerte
sin pagarla. La díada link/monitor es la gramática completa de la
supervisión de Erlang: compartir destino o atestiguarlo.

## 23.2 El almacén: la verdad vive en el disco

La frase fundacional de Orleans es que el estado de un grain vive en un
*storage* externo, y la activación es solo una caché. El capítulo 18 lo
simuló con RAM del silo; el 21 trajo la escritura al disco; este
capítulo junta las piezas: cada actor es un registro de 48 bytes en
`/disk/silo.store`, y **cada mutación persiste su registro** —
write-through hasta el final.

```mermaid
flowchart LR
    C["actors call count-a 5"] --> S["silo: behave()<br/>estado 7 → 12"]
    S -->|"SEEK reg·48 + WRITE"| V["VFS"] --> E["ext2<br/>(caché, cap. 21)"] --> B["blk"] --> D[("disk.img")]
    D -.->|"READ_BIG al arrancar:<br/>censo resucitado"| S
```

Lo delicioso de la implementación es lo POCO que necesitó: el silo
habla con el VFS como cualquier proceso (OPEN con O_CREAT, SEEK del
cap. 21, WRITE en dos trozos de 24 bytes, READ_BIG por grant para
cargar el censo entero de una vez). Ser "un agente más" significa que
toda la infraestructura de los últimos doce capítulos le sirve gratis.

## 23.3 La demo que no debería funcionar

```text
K$ actors call count-a 7
count-a -> 7
    ... APAGA QEMU. Enciéndelo de nuevo ...
K$ actors list
[silo] censo resucitado del almacen de disco
count-a      dormido         1         0       0
K$ actors call count-a 5
[silo] actor reactivado: recuerda su estado
count-a -> 12                       ← 7 + 5, a través de un apagado
```

Ese `12` cruza dos muertes: la desactivación (cap. 18) y el apagado de
la máquina entera. El actor `count-a` es, en el sentido técnico de la
palabra, **inmortal**: su identidad es su nombre, su verdad es su
registro, y su activación es siempre un detalle de caché. Todos
despiertan "dormidos", con sus mensajes y reinicios de la vida
anterior; los eventos de monitor y los links son deliberadamente
efímeros — la distinción durable/efímero es una decisión de diseño por
campo, y el capítulo la toma en voz alta.

Y como el almacén es un archivo ext2 de verdad, `e2fsck` sigue
auditando desde el host todo lo que el silo escribe. La pila completa
de la prueba: actors.c → silo → VFS → ext2 → blk → virtqueue —
el runtime de actores persistiendo sobre su propio sistema operativo.
