# coreutils: cien herramientas y tres jueces

binutils fue el examen sorpresa; tcc, la prueba de madurez. Faltaba el
tribunal popular: **GNU coreutils**, las cien herramientas que
cualquier mano teclea sin pensar — `ls`, `cp`, `rm`, `sort`, `date` —
y que entre todas tocan cada esquina de un POSIX con una confianza
ciega que ningún examen diseñado alcanza. Si la ventanilla del
capítulo 38 tiene grietas, coreutils las pisa todas.

## 40.1 Un binario, cien nombres

coreutils se compila con `--enable-single-binary=symlinks`: **un solo
ELF de 1.7 MB** y una granja de cien enlaces simbólicos — `ls`,
`cp`, `mv`... todos apuntando a `coreutils`, que mira su `argv[0]`
para saber quién le toca ser. La elegancia del arreglo es que
*depende* del trabajo del capítulo 38: cada invocación de `ls` es un
`execve` que atraviesa un symlink. La granja vive en `/host/cu`,
creada desde el Mac con `ln -sf` — sobre el APFS al que nos mudamos
precisamente para esto.

La primera tanda fue un desfile: `uname -a` dice `Linux kos 6.0.0-kos
aarch64`, `echo` saluda, `sha256sum` coincide byte a byte con el Mac,
`seq`, `factor`, `tr`, `sort | head` encadenados por tuberías... y
`ls -l` imprime el listado con la flecha
`enlace-de-kos -> desde-el-mac.txt`: detrás de esa flecha hay un
`getdents`, un `lstat` que no sigue y un `readlink` — toda la
maquinaria nueva trabajando en una línea.

## 40.2 Las cuatro facturas

**La pila.** `wc` murió con un data abort 263 KB por debajo del tope
de la pila. No es un bug suyo: coreutils guarda buffers de un cuarto
de megabyte en variables locales, porque en Linux la pila crece sola
bajo demanda. La nuestra es un rectángulo fijo — así que el
rectángulo creció a 512 KB. (El *stack growth* de verdad — una página
de guarda y un page fault que amplía — es ejercicio, y de los buenos.)

**La hora.** `date` vivía en enero de 1970: `CLOCK_REALTIME` era el
contador del timer, segundos desde el arranque. La máquina virt trae
un reloj de pared — el PL031, que cuenta segundos UNIX — y el kernel
ahora lo lee **una vez** al arrancar, como lee el Device Tree: una
lectura no es un driver. `date` contesta el día de hoy; el agente rtc
con alarmas queda de ejercicio.

**El dirfd.** La factura gorda. `mv /disk/aa /disk/bb` con `bb`
existente falló con un absurdo "inter-device move failed" y un EROFS
fantasma. El strace de la casa (tercera salida) mostró la causa:

```text
openat(AT_FDCWD, "/disk/bb", O_DIRECTORY) = 3
renameat2(AT_FDCWD, "/disk/aa", 3, "aa")  = -18   ← ¡dirfd = 3!
unlinkat(3, "aa", AT_REMOVEDIR)           = -30
```

coreutils trabaja **relativo a directorios abiertos**: abre el
destino y opera con rutas como `"aa"` respecto a ese fd. Nuestro
puente llevaba cuarenta capítulos suponiendo `AT_FDCWD`: resolvió
`"aa"` contra el cwd, lo enrutó al ramfs (raíz), y de ahí el EXDEV y
el EROFS — errores verdaderos de una pregunta mal oída. El arreglo
recorre la casa entera: el VFS ya **recuerda la ruta con la que se
abrió cada fd**, el dirfd viaja del puente al VFS en el `corr` del
mensaje (fd+1; 0 es AT_FDCWD), y `resolve_path` acepta esa base en
lugar del cwd. De regalo, `fchdir` salió gratis — el VFS ya sabía a
dónde.

**El inodo cero.** `du -s` de un directorio de 854 KB contestaba
"1.0K", sin un solo error. La pista era esa perfección: `du` deduplica
por el par `(st_dev, st_ino)` para no contar dos veces los enlaces
duros — y nuestro `write_stat` rellenaba **cero para todos**. Para
`du`, el árbol entero era un único archivo ya visto. Ahora `st_ino`
lleva el id del FS y `st_dev` el agente que lo sirve: `du` dice 854K,
que es la verdad.

## 40.3 Los flecos con oficio

- `rmdir` no existía: `unlinkat` traía el flag `AT_REMOVEDIR` y lo
  ignorábamos. En ext2 es el espejo exacto del mkdir del capítulo 26
  (cinco escrituras de vuelta, contando el link que el `..` del
  difunto le devuelve al padre); en 9P es el mismo verbo con un flag.
- `yes | head -2` imprimía "Broken pipe" en vez de callarse: el EPIPE
  llegaba sin su compañera de toda la vida, **SIGPIPE**. El primer
  intento la posteó por la ventanilla del PEA y chocó con el peaje de
  privilegio; la señal del kernel al que corre tiene ahora su propia
  puerta. `yes` muere con el 141 (128+13) de manual.
- `tac` y `sort` quieren archivos temporales: `TMPDIR=/disk/tmp`, en
  el ext2 — el único FS nuestro con escritura y persistencia.
- `df` corre (con ceros honestos de nuestro statfs) pero pide
  `/proc/mounts` para la tabla: el procfs es ejercicio desde hace
  treinta capítulos y lo sigue siendo.
- El árbol de `/host/include` tiene rutas que no caben en los 32
  bytes de la casa: `du` recibe `ENAMETOOLONG` y lo dice con
  educación. La frontera es vieja, confesada, y hoy por fin un
  programa la pisó.

## 40.4 El veredicto de los tres jueces

```text
K$ /host/cu/date
Thu Dec  4 2026 ...                    ← la hora del mundo
K$ /host/cu/wc /host/posix.c
 128  626 4730 /host/posix.c           ← y wc por fin lee argv
K$ /host/cu/sha256sum /host/grande.txt /host/copia.txt
44740e88...  /host/grande.txt
44740e88...  /host/copia.txt           ← cp byte-perfecto
K$ /host/cu/mkdir /disk/cu40 ; mv ; rmdir     ← nacer, mudarse, morir
K$ /host/cu/yes | /host/cu/head -2
y
y                                      ← y silencio: SIGPIPE
```

Tres jueces distintos han fallado ya sobre la misma ventanilla: el
examen `posix(1)` de la casa (56/56 en los dos FS), `e2fsck` sobre
cada byte que tocó el ext2, y ahora el uso ciego de cien herramientas
que nadie adaptó. La cuenta de esta temporada completa — binutils,
tcc, coreutils — en el *kernel* es de una modestia que confirma la
tesis: un readv, un fcntl desalojado del carril rápido, un puñado de
stubs sinceros, el dirfd en un campo de mensaje que estaba libre, una
lectura de reloj. Todo lo demás fue espacio de usuario: agentes que
aprendieron verbos nuevos sin que el kernel se enterara.

## 40.5 Ejercicios

1. **La pila que crece.** Página de guarda + page fault que amplía el
   rectángulo hasta un tope. El COW del cap. 12 te enseñó todo lo que
   necesitas.
2. **procfs.** Un agente `proc` que sirva `/proc/mounts` (pregúntale
   al VFS por su tabla, cap. 29) — y `df` completa su informe.
3. **El agente rtc.** El PL031 tiene alarma e interrupción: un driver
   de veinte líneas, y `sleep` hasta podría dormir sin timer del
   kernel. De paso: `date -s` (settimeofday) para ajustar la hora.
4. **Rutas largas.** Los 32 bytes inline se quedaron cortos para
   `asm-generic/hugetlb_encode.h`. El PATH_ARG del cap. 38 ya sabe
   trocear: generalízalo a un protocolo de rutas por fragmentos.
5. **mtime de verdad.** `ls -l` fecha todo en 1970 y `make` (cuando
   lo portes) necesitará tiempos reales: añade mtime al contrato FS —
   LOOKUP lo tiene fácil; escribirlo en ext2, no tanto.
