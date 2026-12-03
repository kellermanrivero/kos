# Capítulo 30 — Migración: un actor se muda de silo

El gran pendiente "de siempre" del epílogo, y el cierre natural del
libro: si un actor es solo su nombre y su registro de 48 bytes
(cap. 23), mudarlo de silo debería ser... mover 48 bytes. Este
capítulo lo comprueba con dos silos corriendo a la vez — el segundo,
cómo no, **el mismo binario otra vez** (slot 11, con `x0 = 2` para que
su almacén sea `silo2.store`; el truco del cap. 29, reutilizado al
día siguiente).

## 30.1 El protocolo de mudanza

Tres mensajes, estilo de la casa:

```mermaid
sequenceDiagram
    participant C as actors (shell)
    participant A as silo 7 (origen)
    participant B as silo 11 (destino)
    C->>A: SILO_MIGRATE {count-m, dest=11}
    A->>B: SILO_TAKE {nombre, estado; msgs/reinicios en corr}
    B->>B: ¿nombre libre? fila nueva, DORMIDO, store_save
    B-->>A: SILO_TAKE_R ok
    A->>A: borrar fila, links, monitores; tumba en SU almacén
    A-->>C: emigró
```

El orden importa y es el de toda transferencia con dos dueños: el
origen NO borra hasta el acuse del destino — si la oferta falla
(nombre ocupado: EEXIST; silo lleno: ENOSPC), el actor no se movió de
casa. El inmigrante llega **dormido**: puro Orleans — migrar es mover
la verdad (el registro), no la activación, que es siempre un detalle
de caché. Links y monitores no viajan: eran relaciones vecinales.

## 30.2 La demo

```text
K$ actors call count-m 40          ← vive en el silo 7
K$ actors migrate count-m 11
count-m emigro al silo 11 con su estado a cuestas
K$ actors list                     ← el 7, vacío
K$ actors list @11
count-m      dormido         1     ← msgs intactos, dormido
K$ actors call count-m 2 @11
count-m -> 42                      ← 40 + 2: el estado cruzó de silo
```

Y la línea que enseña más que todas:

```text
K$ actors call count-m 100         ← otra vez al silo 7
count-m -> 100                     ← ¡un count-m NUEVO, desde cero!
```

Tras la mudanza, el silo 7 ya no recuerda a `count-m` — y la
activación virtual, fiel a su doctrina, **crea otro**. Ahora hay dos
actores con el mismo nombre en silos distintos. No es un bug: es la
confesión final del libro — lo que falta para un Orleans completo es
el **directorio de grains**, la pieza global que responde "¿en qué
silo vive este nombre?" antes de cada llamada. Nuestro cliente elige
el silo a mano (`@11`); el de Orleans consulta el directorio. Esa
pieza — distribuida, consistente, con las migraciones corriendo
debajo — es un sistema entero por derecho propio, y el lector que ha
llegado hasta aquí tiene TODAS las herramientas para intentarla:
mensajes, almacenes, supervisión, y un libro de cicatrices.

## 30.3 El viaje completo, por última vez

`actors migrate` es un binario musl que habla syscalls nativas; la
orden cruza el puente como mensaje; el silo origen serializa un actor
cuya verdad vive en un ext2 escrito por nosotros sobre un virtio
nuestro; la oferta viaja por un buzón del kernel; el destino la
persiste en OTRO archivo del mismo disco; y dos acuses después, el
shell imprime una frase en español. Treinta y un capítulos de piezas,
y ninguna de adorno. El sistema es tuyo: múdalo todo.
