# Capítulo 16 — El directorio actual: un interludio

Tras tres capítulos de maquinaria pesada — COW, tuberías, señales,
grants — una deuda pequeña y civilizada: `cd` y `pwd`. Pequeña, pero
con dos lecciones de arquitectura escondidas, que es exactamente por lo
que el epílogo la tenía en la lista.

## 16.1 ¿De quién es el cwd?

El "directorio actual" es estado **por proceso** que solo tiene sentido
para quien entiende de rutas. El kernel de K OS no sabe qué es un
directorio — así que el cwd vive donde vive todo lo que sabe de rutas:
en el VFS, una entrada por dueño junto a su tabla de descriptores. El
puente se limita a traducir: `chdir` y `getcwd` son dos mensajes más.

La resolución es un pliegue de componentes (`resolve_path`): parte de
la raíz si la ruta es absoluta o del cwd si no, y normaliza `.` y `..`
por el camino. Con eso, `cd ..` en la raíz es un no-op (como manda la
tradición) y `cd disk/docs` desde `/` funciona igual que `cd docs`
desde `/disk` — aunque eso implique **cruzar de sistema de archivos**:
el cwd es una ruta, no un nodo, y el enrutado al ramfs o al ext2 se
decide en cada open. (Un VFS adulto guardaría el nodo, con vnodos y
refcounts; la ruta es el atajo honesto de esta casa.)

Dos consecuencias caen gratis de la infraestructura del capítulo 13: el
hijo **hereda** el cwd en el aviso de fork (junto a sus descriptores), y
la muerte lo limpia en el FD_EXIT.

## 16.2 Por qué `cd` es un builtin, a la fuerza

La segunda lección es un clásico de las entrevistas: ¿por qué `cd` no
puede ser un programa en `/bin`? Ejecútalo mentalmente: sh forkea,
el hijo hace `chdir("/disk")`... y muere. El cwd que cambió era EL
SUYO — el del hijo — y se fue con él a la tumba. El del shell, intacto.
Por eso `cd` vive dentro de sh, junto a `exit`: son las dos órdenes que
deben mutar al propio shell, no a un descendiente. `pwd`, en cambio, sí
es un programa normal: leer no muta nada.

## 16.3 Pruébalo

```sh
$ make run
K$ pwd
/
K$ cd disk            ← del initramfs al ext2, sin enterarte
K$ pwd
/disk
K$ ls                 ← ls sin argumentos ahora lista "."
lost+found/  README  docs/  grande.txt
K$ cd docs
K$ cat nota.txt       ← ruta relativa, resuelta por el VFS
K OS: microkernel de agentes.
K$ cd ..
K$ cd noexiste
cd: no existe (o no es directorio): noexiste
K$ cd                 ← a casa (la raíz)
```
