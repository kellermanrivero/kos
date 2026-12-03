# La ventanilla POSIX completa: el caso ar

El capítulo anterior terminó con una confesión: `ar` moría con
`invalid operation` y no sabíamos por qué. Cerramos ofreciendo dos
hipótesis — ¿un `fstat` con campos en cero? ¿un `lseek` quisquilloso?
— y este capítulo empieza admitiendo que **las dos eran falsas**. La
verdad resultó mejor que cualquier hipótesis, y pagarla costó la
ventanilla POSIX entera: fcntl de verdad, symlinks, rename, enlaces
duros, pread, O_APPEND y un nanosleep que de verdad duerme. Al final
del capítulo, binutils aprueba 11 de 11.

## 38.1 El strace de la casa

Para cazar a `ar` hacía falta ver el mundo como él lo ve. La
herramienta clásica es `strace`: volcar cada syscall con sus
argumentos y su retorno. La nuestra cabe en veinte líneas de puente:
una variable `STRACE_ID` con el agente bajo vigilancia, y un bloque al
final de `linux_syscall` que imprime nombre, argumentos, la ruta si la
syscall lleva una, y el resultado. Se arma desde `sys_execve` cuando
la ruta del binario termina en el sospechoso.

La primera sesión fue una lección de lectura:

```text
openat(".../stEEMNLP", O_RDWR|O_CREAT|O_EXCL, 0600) = 5
mmap(...)  = ...
mmap(...)  = ...
close(5) = 0
close(5) = -9
/host/bin/ar: /host/libhola.a: invalid operation
```

Cuatro datos y una historia entera. `ar` no escribe el archive en su
sitio: crea un temporal (`stEEMNLP`, el `mkstemp` de toda la vida),
escribe ahí, y al final lo renombra sobre el destino — por eso el
capítulo 37 nunca vio morir al archivo real. El doble `close` es una
firma: alguien dentro de BFD cerró el fd (el primero devuelve 0) y
luego `ar.c` lo cerró otra vez (el segundo devuelve `-EBADF`). Esa
firma apunta a una función exacta de BFD, `bfd_fdopenw`, cuyo camino
de error hace precisamente eso: cerrar el fd y declarar
`invalid_operation`.

¿Y por qué entra en el camino de error? Porque su hermana
`bfd_fdopenr` pregunta primero **en qué modo está abierto el fd**:

```c
fdflags = fcntl (fd, F_GETFL, NULL);
switch (fdflags & O_ACCMODE) {
  case O_RDONLY: mode = "rb"; break;   /* ← aquí caímos */
  case O_WRONLY:
  case O_RDWR:   mode = "r+b"; break;
}
```

Nuestro puente contestaba `0` a todos los `fcntl`. Cero, casualmente,
es `O_RDONLY`. BFD abrió su propio temporal — recién creado con
`O_RDWR` — convencido de que era de solo lectura, y `bfd_fdopenw`
rechazó escribir en él. `ar` nunca estuvo roto: **le mentimos y actuó
en consecuencia**.

## 38.2 La cicatriz: dos despachadores, una verdad

Lo delicioso del caso es que el puente *ya no mentía*. La primera
corrección fue obvia — que `fcntl(F_GETFL)` conteste los flags reales
— y no cambió nada: el strace mostraba que **la syscall 25 jamás
llegaba al puente**. Imposible, hasta que dejas de mirar el puente.

En el capítulo 24 construimos el carril rápido: las syscalls "puras"
esquivan el candado gigante y se contestan en el acto. Y entre ellas,
desde entonces, estaba esta línea:

```rust
25 | 29 | 135 | 215 | 226 => 0, // stubs que asienten (fcntl/ioctl/...)
```

Cuando se escribió, el puente contestaba `0` a fcntl igual que el
carril: dos mentirosos sincronizados son indistinguibles de la verdad.
Catorce capítulos después el puente aprendió a decir la verdad — y el
carril rápido siguió contestando por él, más rápido y con el candado
sin tocar. El puente instrumentado juraba que la llamada no existía,
porque para él no existía.

```mermaid
flowchart LR
    AR[ar: fcntl F_GETFL] --> T{trap EL0}
    T -->|carril rápido, cap. 24| F["0 (= O_RDONLY)"]
    T -.->|"nunca llega"| P[puente: la verdad del VFS]
    F --> B[BFD: 'es de solo lectura']
    B --> X[invalid operation]
```

La moraleja se gana su sitio junto al exit nativo del capítulo 37 —
aquel `svc 93` que mataba sin avisar al PEA. Son la misma especie:
**dos despachadores para la misma pregunta acaban dando dos
respuestas**. Un stub solo puede vivir en el carril rápido mientras
*todos* los caminos cuenten la misma mentira; en cuanto una syscall
aprende a decir la verdad, hay que desalojarla del carril. `fcntl` e
`ioctl` salieron; `sigprocmask`, `munmap` y `mprotect` se quedan —
siguen siendo mentiras uniformes.

## 38.3 fcntl e ioctl, ya con la verdad

El `F_GETFL` de verdad exige que alguien recuerde los flags del
`open`. El dueño natural es el VFS: su tabla de archivos abiertos
(cap. 13) gana un campo `flags`, y una ventanilla nueva — `FD_CTL` —
contesta cuatro preguntas: dame los flags, cámbialos, trunca a esta
longitud, y ¿qué *clase* de fd eres? Esa última pregunta arregla de
rebote una mentira vieja: `ioctl` contestaba `0` a todo, con lo que
`isatty()` daba *sí* para archivos, tuberías y lo que fuera. Ahora
solo la consola es terminal (`TIOCGWINSZ` devuelve el 80×24 de toda la
vida) y el resto recibe su `-ENOTTY` — musl elige bien sus buffers y
`ls | wc` deja de creerse delante de una pantalla.

## 38.4 Dos rutas no caben en un mensaje

`rename`, `link` y `symlink` hablan de **dos** rutas, y nuestro
mensaje de 64 bytes carga 32 de carga útil. La solución es de
protocolo, no de estructura: la primera ruta viaja antes, en un
mensaje `PATH_ARG` que el servidor guarda por remitente; el verbo
llega después con la segunda. Dos mensajes, cero estructuras nuevas, y
el mismo truco sirve puente→VFS y VFS→FS.

El VFS resuelve ambas rutas (cwd, `..`, montajes) y exige que caigan
en el mismo FS — cruzar montajes es `-EXDEV`, como manda POSIX. Luego
delega: el contrato FS gana `FRENAME`, `FLINK`, `FSYMLINK` y
`FREADLINK`.

## 38.5 Symlinks: tres sistemas de archivos, tres respuestas

**En 9P** no hubo que inventar nada: `Tsymlink`, `Treadlink`,
`Trenameat` y `Tlink` existen desde que el protocolo es `.L`. El
agente ninep los habla y QEMU los traduce a symlinks *reales* del
Mac. La única sorpresa no fue del protocolo sino del **volumen**: el
repositorio vive en exFAT, y exFAT no sabe de enlaces simbólicos. El
share se mudó a APFS (`~/.kos/hostshare`) — la cicatriz más barata del
capítulo, pagada en el Makefile.

**En ext2**, el symlink pequeño es la estructura más elegante del
sistema: si el destino cabe en menos de 60 bytes, se guarda **dentro
del inodo**, en el espacio de los doce punteros de bloque. Cero
bloques de datos; el nombre *es* el contenido. Crear uno son dos
escrituras (inodo con modo `0120777`, dirent tipo 7); leerlo es copiar
bytes del propio inodo.

**En ramfs**, la respuesta honesta: `-EROFS` para crear y `-EINVAL`
para leer — el cpio del initramfs no trae enlaces. Importa el detalle
de *contestar*: un FS que ignora un tag deja al VFS esperando una
réplica eterna. En un sistema de mensajes, "no sé hacer eso" también
se dice con un mensaje.

Y el enlace duro, que en ext2 es la lección fundacional del sistema:
una entrada de directorio más apuntando **al mismo inodo**, y
`links_count` que sube. El nombre y el archivo siempre fueron cosas
sueltas; `link` solo lo hace visible.

## 38.6 El bucle de follow vive en el VFS

La primera versión seguía los symlinks dentro de cada FS, y el examen
la tumbó en una línea: un enlace a `/host/px2.txt` guarda una ruta
**del VFS**, con su prefijo de montaje — que el FS no conoce. El FS
resolvía "host/px2.txt" dentro de su propio árbol: `-ENOENT`.

La capa correcta se deduce de la pregunta "¿quién conoce los
montajes?". El bucle vive ahora en el VFS: pide siempre el `LOOKUP`
*sin seguir* (el FS solo confiesa "es un enlace"), lee el destino con
`FREADLINK`, lo resuelve — absoluto desde la raíz del VFS, relativo
contra el directorio del enlace — y vuelve a empezar. Ocho saltos y
`-ELOOP`. Con el bucle arriba, un symlink puede cruzar de `/host` a
`/disk` y nadie abajo se entera.

```mermaid
sequenceDiagram
    participant P as puente
    participant V as VFS
    participant N as ninep
    participant E as ext2
    P->>V: OPEN "/host/px.lnk"
    V->>N: LOOKUP "px.lnk" (nofollow)
    N-->>V: es un symlink
    V->>N: FREADLINK "px.lnk"
    N-->>V: "/disk/datos.txt"
    Note over V: re-resolver: ¡cambia de montaje!
    V->>E: LOOKUP "datos.txt" (nofollow)
    E-->>V: archivo, 103 bytes
    V-->>P: fd
```

## 38.7 La cicatriz del inodo políglota

El primer `unlink` de un symlink en ext2 **tumbó al agente entero**.
`unlink` llama a `truncate` para devolver los bloques, y `truncate`
recorre `i_block` liberando lo que encuentra. Pero en un symlink
rápido `i_block` no guarda punteros: guarda `/host/px2.txt` **en
ASCII**. El código liberó como números de bloque los bytes de una
ruta, corrompió el bitmap y el agente murió con pánico — dejando
además un inodo huérfano que `e2fsck` denunció en la siguiente
sesión (`make redisk`, examen repetido con el agente curado, juez en
silencio).

La regla que deja: **un campo que cambia de significado según el modo
del inodo envenena a todo el que lo recorre sin mirar el modo**. El
arreglo es un guardia de tres líneas al principio de `truncate`; el
recordatorio, que e2fsck siga siendo juez de cada capítulo que toque
el disco.

## 38.8 El resto de la ventanilla

Con la maquinaria grande pagada, el resto fueron traducciones:

- **`pread`/`pwrite`**: malabares con el cursor — guardar, mover,
  operar, devolver. Tres RPCs extra y cero estructuras; correcto
  porque cada proceso POSIX es monohilo en esta casa.
- **`ftruncate(fd, len)`**: el `FTRUNC` del contrato gana longitud.
  Agrandar deja un agujero que se lee como ceros; achicar ajusta
  `i_size` sin liberar los bloques sobrantes — confesado, y es la
  mitad del oficio que los programas reales usan.
- **`O_APPEND`**: con los flags ya viviendo en el VFS, es una línea en
  el camino de escritura: cada write aterriza al final, esté el cursor
  donde esté.
- **`nanosleep`**: el timer del kernel (cap. 27) ya sabía despertar
  agentes; solo hubo que prestárselo a los procesos. Armar el
  despertador, dormir en el buzón, y si llega una señal antes que el
  timer: `-EINTR`, como manda el estándar.
- **`uname`**, **`statfs`**, y los stubs decorativos (`fchmod*`,
  `utimensat`, `fsync`, `getgroups`...): ceros honestos y valores de
  toda la vida, documentados como lo que son.

## 38.9 El examen y la ceremonia

El examen nuevo es `posix(1)`: veintiocho pruebas que recorren la
ventanilla entera e imprimen `OK` o `FAIL` con su errno. Se corre dos
veces — `/host` (9p sobre APFS) y `/disk` (ext2) — porque un contrato
vale lo que su segundo implementador:

```text
K$ /host/posix /disk
== posix: examen en /disk ==
OK   fcntl F_GETFL es O_RDWR
OK   !isatty(archivo)
OK   pread@3
...
OK   lstat ve el enlace
OK   stat ve el archivo
OK   durmio de verdad (>=250ms)
== posix: todo aprobado ==
```

Cincuenta y seis de cincuenta y seis, e2fsck callado, y un detalle
para enmarcar: `ls -la` **en el Mac** muestra `enlace-de-kos ->
desde-el-mac.txt` — un symlink de APFS creado por una syscall que
cruzó un puente, cuatro agentes y un protocolo de Bell Labs.

Y la ceremonia que este capítulo le debía al anterior:

```text
K$ /host/bin/ar rcs /host/libhola.a /host/hola.o
K$ /host/bin/ar t /host/libhola.a
hola.o
K$ /host/bin/ld -u _start -o /host/hola3 -L/host -lhola
K$ /host/hola3
hola desde un binario nacido en K OS
```

Una biblioteca creada por `ar` dentro de K OS, enlazada con `-lhola`
dentro de K OS, ejecutada dentro de K OS. **Once de once.** El
catálogo del capítulo 37 queda saldado: no faltaba ninguna syscall —
faltaba dejar de mentir en una que ya existía.

## 38.10 Ejercicios

1. **`..` en destinos de symlink.** El `join` de la casa no digiere
   `enlace -> ../otro/sitio`. `resolve_path` ya sabe; conéctalos.
2. **Symlinks en mitad de la ruta.** El bucle del VFS solo sigue el
   componente final: `/host/dir-enlazado/archivo` falla. Seguirlos
   exige partir la ruta componente a componente en el VFS. Mide el
   precio en mensajes.
3. **`F_DUPFD` con mínimo.** Nuestro `fcntl(F_DUPFD, n)` ignora `n` y
   da el fd libre más bajo. Haz que respete el mínimo y encuentra qué
   programa clásico lo nota (pista: shells redirigiendo).
4. **El symlink lento.** Si el destino no cabe en el inodo, ext2 lo
   guarda en un bloque de datos. Impleméntalo y haz que `readlink`
   distinga ambos por `i_blocks`.
5. **Liberar al achicar.** Nuestro `ftruncate(fd, 5)` sobre un archivo
   de 100 bytes deja los bloques de la cola asignados. Libéralos sin
   romper el caso del agujero — y que e2fsck siga callado.
