# Capítulo 21 — La escritura: el disco deja de ser un museo

Hasta hoy, /disk era una vitrina: un ext2 real que solo se miraba. Este
capítulo paga la deuda doble del 15 — "el caché de bloques en ext2, y
la escritura" — y la paga con juez externo: al final, `e2fsck` audita
desde el host lo que K OS escribió, bloque a bloque, bit a bit.

## 21.1 La simetría del virtio: un flag de diferencia

La escritura empieza abajo. Una petición virtio-blk de escritura es la
de lectura con dos cambios quirúrgicos: el tipo en la cabecera (OUT en
vez de IN) y el flag del descriptor de datos — en una lectura el
DISPOSITIVO escribe el buffer (flag WRITE); en una escritura lo lee, y
el flag desaparece. La dirección del viaje vive en un bit. El blk gana
`BLK_WRITE_BIG`: sectores enteros, traídos por grant desde el ext2.

## 21.2 La caché de bloques: 32 líneas y un truco de grants

Entre el ext2 y el disco se instala una **caché write-through** de
32 × 1 KB con mapeo directo (el bloque N vive en la línea N % 32, y
desaloja sin ceremonia a quien estuviera — write-through: nada que
salvar). Toda lectura de metadatos y de contenido pasa por ella; las
relecturas no tocan el disco:

```text
K$ bench /disk/mediano.txt      ← fría: del disco
bench: 24000 bytes en 4 ms (5859 KB/s)
K$ bench /disk/mediano.txt      ← caliente: de la caché
bench: 24000 bytes en 1 ms (23437 KB/s)
```

El truco sabroso es CÓMO se llena: el ext2 le otorga al blk un grant
sobre **su propia línea de caché** y el driver deposita los sectores
ahí directamente — la maquinaria del capítulo 15, reutilizada hacia
dentro. Y la lección de ingeniería honesta: la caché es más pequeña que
`grande.txt` (200 bloques contra 32 líneas), así que ese archivo la
atraviesa sin beneficio. Una caché no es magia; es una apuesta sobre el
patrón de acceso, y conviene saber cuándo se pierde.

## 21.3 Escribir de verdad: bitmaps, contadores, inodos

Escribir un bloque existente es fácil (cáche + flush). Lo serio empieza
al CRECER, porque el ext2 es un sistema de contabilidad por triplicado:

- **Asignar un bloque**: buscar un cero en el bitmap de bloques,
  encenderlo, y descontar en DOS contadores (el del grupo y el del
  superbloque). Limpiarlo a cero, además: trae la basura de su vida
  anterior.
- **Apuntarlo en el inodo**: el puntero directo, el tamaño nuevo, y el
  campo que todo el mundo olvida — `i_blocks`, que cuenta sectores de
  512 y que e2fsck coteja sin piedad.
- **Crear un archivo** (`O_CREAT`): asignar un inodo (su bitmap, sus
  dos contadores), estrenarlo (modo 0644, un link), y el paso bonito:
  insertar el **dirent** partiendo en dos una entrada con holgura del
  directorio — el `rec_len` de ext2 es una lista enlazada disfrazada de
  array, y crear un archivo es cirugía de punteros dentro de un bloque.
- **Truncar** (`O_TRUNC`): el camino inverso COMPLETO — liberar
  directos, los bloques listados por el indirecto, el indirecto mismo,
  y devolver cada contador a su sitio. La pereza aquí no es opción:
  un tamaño cero con bloques colgando es exactamente lo que un fsck
  existe para denunciar.

Arriba, el VFS enruta: `WRITE`/`WRITE_BIG` sobre un nodo Fs van al
agente del FS (el grant del proceso se reexporta, como en las
lecturas), `lseek` por fin existe (el cursor vivía en el VFS desde el
cap. 13; solo faltaba moverlo), y el ramfs responde a todo esto con un
digno `-EROFS`. El shell estrena `>`:

```sh
K$ echo hola desde k os > /disk/saludo.txt    ← O_CREAT: nace un inodo
K$ cat /disk/saludo.txt
hola desde k os
K$ echo reescrito > /disk/saludo.txt          ← O_TRUNC: renace limpio
K$ cat /etc/motd > /disk/copia.txt            ← del initramfs al disco
```

## 21.4 El juez externo

La persistencia obligó a un cambio de contrato: `make run` ya NO
regenera el disco (un disco que se borra en cada arranque no es un
disco; `make redisk` lo rehace a voluntad). Así que apaga QEMU,
arráncalo de nuevo: `saludo.txt` sigue ahí, diciendo `reescrito`.

Y el examen final, desde el host:

```text
$ e2fsck -fn target/disk.img
Pass 1: Checking inodes, blocks, and sizes
Pass 2: Checking directory structure
Pass 3: Checking directory connectivity
Pass 4: Checking reference counts
Pass 5: Checking group summary information
target/disk.img: 19/128 files, 267/1024 blocks
```

Ni una queja. Los inodos que K OS creó, los dirents que partió en dos,
los bitmaps que encendió y los contadores que descontó pasan la
auditoría de la herramienta que lleva treinta años encontrando
corrupción ajena. Para un sistema de archivos, no existe diploma mejor.

Alcance confesado: crecer solo por bloques directos (archivos nuevos
≤ 12 KB), crear solo en directorios con hueco, sin borrar archivos ni
crear directorios. Cada límite es un ejercicio con las herramientas ya
en la mesa.
