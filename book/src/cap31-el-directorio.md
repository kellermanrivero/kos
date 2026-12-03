# Capítulo 31 — El directorio de grains: nadie pregunta dónde

El capítulo 30 terminó con dos actores del mismo nombre en silos
distintos y una confesión: faltaba el **directorio** — la pieza global
de Orleans que responde "¿en qué silo vive este nombre?" antes de cada
llamada. Este capítulo la construye, y el tamaño de la pieza es la
primera lección: ~100 líneas. La magia de los sistemas distribuidos
rara vez está en el componente; está en el contrato.

## 31.1 Tres reglas y una política

El directorio (`gdir`, slot 12 — otro agente más) vive de tres reglas:

1. **Preguntar es colocar.** Un nombre desconocido se asigna en el
   acto: hash del nombre módulo los silos de la instalación. La
   colocación determinista es el corazón barato de Orleans — dos
   clientes que preguntan por `count-d` a la vez reciben la misma
   respuesta sin coordinarse.
2. **Las mudanzas las refleja, no las gobierna.** El silo origen envía
   `DIR_SET` al consumarse la migración (cap. 30), fire-and-forget.
3. **Solo sabe lo que pasa por él.** Quien hable con un silo a dedo
   (`@11`) es invisible al directorio — exactamente como en Orleans,
   donde el directorio es parte de la biblioteca cliente, no un
   policía. La transparencia es un contrato social, no una cárcel.

La pista (`hint`) de la consulta resuelve la colocalización: `link` y
`monitor` exigen vecindad, así que el cliente busca al primero y
sugiere su silo para el segundo. Dos actores nuevos enlazados nacen
juntos, siempre.

## 31.2 La demo: la transparencia, cobrada

```text
K$ actors call count-d 10        ← sin @: el directorio lo coloca
count-d -> 10
K$ actors migrate count-d 11
count-d emigro al silo 11 con su estado a cuestas
K$ actors dirs
count-d      11                  ← el directorio ya lo sabe
K$ actors call count-d 5         ← LA línea: sin decirle el silo
count-d -> 15                    ← lo encontró en su casa nueva
```

Esa penúltima orden es idéntica a la primera — y entre ambas, el actor
cambió de proceso anfitrión, de almacén en disco y de buzones. El
cliente no se enteró de nada. Eso es un sistema distribuido con
directorio: la ubicación degradada a detalle de implementación.

Confesiones de tamaño justo: la membresía de silos es una constante
(dos), el directorio no es persistente ni replicado (muere él, muere
el mapa — en Orleans es una tabla distribuida con su propio protocolo),
y migrar a tu propio silo es una mudanza de cero metros que devuelve
éxito sin mover un byte (la primera versión se ofrecía el actor a sí
misma y confundía su oferta con la respuesta: los RPC a uno mismo son
el espejo en el que todo protocolo debe mirarse una vez).
