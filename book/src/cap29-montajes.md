# Capítulo 29 — La tabla de montajes: un mount de verdad

Desde el capítulo 10, la ruta `/disk` era un `if` cableado en el VFS —
un montaje de atrezzo. La lista tercera pedía "un segundo disco y un
`mount` de verdad", y las dos mitades se demuestran mutuamente: el
segundo disco exige que el enrutado sea una TABLA, y la tabla convierte
el montar y desmontar en operaciones de datos, no de código.

## 29.1 El segundo disco: la tesis de agentes, cobrada

¿Qué hace falta para soportar un segundo disco virtio con su propio
ext2? En un kernel monolítico: estructuras de dispositivo, major/minor,
registro de drivers. Aquí: **ejecutar los mismos dos binarios otra
vez**. `boot/blk` y `boot/ext2` se instancian en dos slots nuevos
(BLK2=9, EXT2B=10); el blk recibe su MMIO e IRQ por registros de
arranque, como siempre, y el ext2 estrena UN parámetro — el slot de su
driver — que llega por `x0`. Dos agentes, cuatro instancias, cero
líneas de driver nuevas. El modelo de actores no era una metáfora:
era un plan de negocio.

## 29.2 La tabla

El VFS cambia su `if` por una tabla de `(prefijo → agente FS)` con
cuatro entradas, consultable (`MOUNTS`), ampliable (`MOUNT_ADD`) y
reversible (`UMOUNT`) en caliente. El `readdir` de la raíz emite cada
prefijo vivo (sondeado una vez, perezosamente), y la demo enseña algo
que ningún `if` podía:

```text
K$ mount
/disk             6 vivo
/disk2           10 vivo
K$ echo escrito en el 2 > /disk2/x.txt
K$ mount -u disk2
K$ mount 10 datos2            ← el MISMO agente, otro nombre
K$ cat /datos2/x.txt
escrito en el 2               ← el archivo sobrevivió al re-montaje
```

Montar es dar nombre, no encender hardware: el agente 10 nunca se
enteró de su mudanza. (Los fd abiertos sobreviven al umount — apuntan
al agente, no al prefijo; confesado como semántica, no como bug.)

## 29.3 La cicatriz: los discos cruzados

El primer arranque con dos discos fue una comedia de identidades:
`/disk/README` "no existía", pero escribir en `/disk2` funcionaba.
El `wc` dio la pista forense: 29 bytes, 4 palabras — exactamente
`cat: no existe: /disk/README` — estábamos midiendo nuestro propio
mensaje de error. Diagnóstico: **QEMU puebla los slots virtio-mmio en
orden INVERSO a la línea de comandos** — hd0 acaba en el último slot
del Device Tree, hd1 en el penúltimo. Nuestro "primer blk encontrado"
era hd1: los discos estaban cruzados y cada ext2 servía al disco del
otro. La sonda ahora cuenta desde el final, y la moraleja se archiva
junto a la del slot-con-offset del cap. 10: *el orden de enumeración
del firmware es una promesa de NADIE*.

Y una multa reincidente para la bitácora: el listado de `mount` salía
truncado a un carácter porque el flag "vivo" se escribió en `data[1]`
— que es LA LONGITUD del payload inline. Tercera vez que esa trampa
cobra (caps. 11 y 15 ya pagaron); va empaquetado en `data[0]`, como
los demás.

Ambos discos pasan `e2fsck` tras la sesión, cada uno con su historia.
