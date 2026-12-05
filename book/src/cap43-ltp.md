# LTP: el juez que trae su propia báscula

El segundo tribunal que pidió el lector es de otra categoría. El Linux
Test Project no es la suite de una libc: es la batería con la que se
valida **el kernel de Linux** — miles de exámenes, uno por syscall,
mantenidos por la gente que rompe kernels por oficio. Compilamos un
subconjunto curado: 476 binarios estáticos de los directorios que
juzgan exactamente la superficie que K OS declara tener (open, fork,
señales, locks, tiempos... y a propósito, los jueces de nuestras
mentiras: select, poll, los rlimit).

El verdugo es el mismo `runtest` del capítulo 42 — el `sigtimedwait`
que pagamos allí preside también este tribunal. La diferencia es que
LTP no llega con preguntas: llega con **su propia báscula**. Su arnés
(`tst_test`) monta un andamiaje completo antes de cada examen, y cada
pieza del andamiaje resultó ser una factura:

## Las cuatro facturas del andamiaje

**1. Cinco caracteres, 476 decapitados.** Cada test crea su tmpdir:
`/disk/tmp/LTP_001xxxxxx/ltp_001_22` — 34 bytes. La frontera de los 32
bytes de ruta de esta casa (confesada desde el cap. 40) los mató a
TODOS con ENAMETOOLONG antes de la primera pregunta. El arreglo fue de
dieta, no de obra: `TMPDIR=/tmp` — el alias corto que el capítulo 42
ya montó sobre el mismo ext2 — y las rutas caen a 29. Los nombres
cortos también son ingeniería. (Los exámenes que caven más hondo de 32
seguirán chocando con la frontera; está en la lista de deudas con
nombre propio.)

**2. La página de resultados es compartida.** El arnés forkea al
examinado de verdad y recoge sus veredictos de una página
`mmap(MAP_SHARED, fd)` — escrita por el hijo, leída por el padre. Esa
era LA frontera de memoria que veníamos confesando. Y la maquinaria
del cap. 12 ya tenía todo lo necesario: los marcos compartidos con
refcount del copy-on-write. Un bit de software nuevo en la PTE (el 56,
vecino del bit 55 del COW) marca la página como compartida, y
`duplicate()` hace el contrato CONTRARIO al fork: mismo marco,
escribible en ambos. El mmap con archivo se materializa entero al
mapear (el contenido se lee al momento; no hay write-back — msync es
un gesto — ni páginas perezosas: la RAM es la verdad, confesado).

**3. /proc/meminfo, o no juegas.** El arnés lee la memoria disponible
antes de CADA examen. No había /proc. Ahora hay un **/proc mínimo**:
nodos sintéticos del VFS cuyo contenido se genera al leer —
`meminfo` dice los marcos libres DE VERDAD (el `mem_info()` del
cap. 12, en kB, como manda la liturgia) y `version` recita el uname.
No es un procfs; son dos archivos con posición de lectura. La
diferencia está confesada y el resto de /proc es el ejercicio 43.1.

**4. El disco como consumible.** Tres rondas de tribunal sedimentaron
cientos de tmpdirs y el ext2 dijo ENOSPC — en la casa del herrero, el
juez se quedó sin mesa. La intendencia terminó siendo tres medidas:
`make redisk` entre plenos; una mesa más grande (el disco de juguete
medía 1 MB; ahora mide 8 — y no es un número caprichoso: 8192 bloques
de 1 KiB son exactamente los bits que caben en UN bloque de bitmap, y
el reservador de este ext2 solo conoce el grupo 0); y el runner barre
`/tmp/LTP_*` después de CADA examen, porque un examen ajusticiado no
limpia su propia mesa.

## La quinta factura: los huérfanos inmortales

Esta factura costó tres plenos enteros y es la lección más barata de
ignorar y más cara de pagar del capítulo. Dos rondas seguidas del
tribunal murieron en el mismo sitio: el examen 145, `fork_procs`, que
forkea mil procesos. Después de él, silencio — tres horas de nada.

El primer sospechoso dejó huella escrita: `aviso póstumo de 21 perdido
(buzón de 2 lleno)`. Cuando un agente muere ajusticiado, es el kernel
quien envía sus avisos póstumos (el FD_EXIT al VFS, el PROC_EXIT al
PEA) — y `ksend_from` confesaba desde el cap. 14 que con el buzón
lleno el aviso se perdía. En una tormenta de mil muertes, perder UN
FD_EXIT deja al VFS creyendo vivo a un muerto, y el siguiente
inquilino del slot hereda sus fantasmas. El arreglo es la **oficina de
cartas muertas**: el aviso que no cabe se guarda en un casillero del
kernel y el cartero del tick lo reintenta hasta entregarlo. La muerte
no puede perderse en el correo.

Y aquí la honestidad obliga: la oficina era necesaria... y no era la
cuña. El pleno siguiente murió en el MISMO examen con el correo
impecable. El tribunal necesitaba otra clase de testigo.

Así que la casa se compró una lupa: una syscall nativa de volcado
(`aga` desde el shell) que imprime la tabla de agentes — estado, líder
y **cuántas syscalls hizo cada uno desde el último vistazo**. El
contador delató todo en dos volcados. Tras cada examen ajusticiado por
timeout quedaban supervivientes; y tras `fcntl34`, once hilos
huérfanos girando a **sesenta mil syscalls por segundo cada uno**
contra el candado gigante. El sistema no estaba colgado: estaba
arrastrando una rastra. Con diez exámenes de sedimento, los mil forks
de `fork_procs` pasaron de menos de un segundo a 27.9; el verdugo de
los 5 segundos lo mataba a media tormenta, cientos de huérfanos más, y
el pleno moría de viejo.

¿Por qué sobrevivían? Una cadena de verdugos miopes. El `runtest` del
cap. 42 mata solo a su hijo directo — el arnés de LTP. Pero el arnés
reagrupa al examinado de verdad en su PROPIO grupo de proceso
(`setpgid`), así que ni matando al grupo del verdugo se le alcanza. En
Linux el huérfano se autodestruye a los 30 segundos con su propia
alarma; aquí el main huérfano estaba atascado en un spinlock de
userspace (sus hilos habían muerto en pleno caos de TBROK, cortesía de
nuestro EINVAL a los OFD locks) y la limpieza no llegaba jamás.

La cura, en tres capas y cada una donde le toca:

1. **`rtg`**, el verdugo de grupo: el hijo nace líder de grupo, el
   timeout mata al grupo entero, y tras CADA veredicto un barrido
   final fumiga lo que el examen dejara vivo.
2. **El runner fumiga la genealogía** entre examen y examen: `kill -9`
   a todo slot de la zona de los procesos. Los agentes del sistema
   contestan EPERM — los intocables del cap. 14 pagan aquí su sueldo.
3. **Regla de mecanismo en el kernel**: a un líder no se le entierra
   con hilos vivos. Sus tablas de páginas son el suelo que los
   hermanos pisan; `reap` los acuchilla y devuelve EAGAIN hasta que el
   último haya caído. Sin esta regla, un fallo de contabilidad en la
   política bastaría para liberar memoria bajo los pies de un hilo
   corriendo — y esa clase de fallo no se confiesa: se previene.

Con la mesa fumigada, `fork_procs` aprobó en frío y en sucio. La
rastra era enteramente obra de los inmortales.

## La sexta factura: el juez que escribió en la mesa

El pleno siguiente —mesa de 8 MB, intendencia entre exámenes— avanzó
limpio hasta el examen 298 y entonces el log dijo lo impensable:
`PANIC en agents/ext2/src/main.rs`. El agente del disco, muerto. Y
dos plenos atrás, el `e2fsck` de rigor había encontrado el disco
corrupto: un bloque de directorio con basura desde el byte cero.
Ambas autopsias tenían el mismo autor, y confesó en el log.

El examen 298 es `open14`, el juez de `O_TMPFILE` — archivos sin
nombre, un oficio que esta casa no tiene. El problema no fue no
tenerlo: fue **ignorar el flag**. `O_TMPFILE` se usa con la ruta de un
DIRECTORIO (`open("/tmp", O_TMPFILE|O_RDWR)`), y nuestro `do_open`,
ciego al flag, hacía lo que entendía: abrir ese directorio, escribible.
El examen escribió sus 4096 bytes de datos... encima de los dirents.
El propio juez lo narró sin saberlo: «looking for the file in '.' —
found a file: » y tras los dos puntos, **nada**: un nombre vacío leído
de la mesa arrasada. Al salir, su limpieza (`rmdir`) recorrió esas
entradas podridas, un `name_len` de basura mandó una rebanada fuera
del bloque, y Rust hizo lo que promete: pánico antes que corrupción
de memoria. El examen anterior, `open13`, había declarado la otra
mitad: «read(2) succeeded unexpectedly» a través de un fd `O_PATH` —
el flag de "mirar, no tocar" que tampoco mirábamos.

La lección tiene nombre: **un flag ignorado no es neutral**. No
honrar `O_TMPFILE` no nos dejaba sin la función: nos dejaba con OTRA
función, destructiva, en su lugar. La cura, de nuevo por capas:

1. **Confesar en la ventanilla**: `O_TMPFILE` devuelve EOPNOTSUPP (el
   juez responde TCONF y sigue); abrir un directorio para escribir
   devuelve EISDIR, como manda Linux.
2. **Vigilar en el mostrador**: read/write sobre un directorio es
   EISDIR; sobre un fd `O_PATH`, EBADF. En los cuatro caminos — los
   sorbos de 32 bytes y los grants grandes.
3. **Desconfiar en el almacén**: el ext2 rechaza escribir en un inodo
   de directorio (EISDIR, por si otra ventanilla se equivoca mañana), y
   sus tres escaneos de dirents verifican que cada entrada quepa en su
   bloque antes de rebanarla: de una entrada podrida se huye con un
   error, no con un pánico. En release, además, aquel `rec_len` de
   basura podía hacer que una resta envolviera y escribiera FUERA del
   bloque: la clase de bug que no se confiesa — se previene.

Con las tres capas, `open14` responde TCONF, `open13` aprueba sus
read/write, y el disco sale del pleno entero con el `e2fsck` en paz.

## El acta

El decimoquinto pleno fue el primero que terminó con la casa en orden:
**los 476 exámenes, de principio a fin**, sin un pánico, sin un ENOSPC,
y con el `e2fsck -fn` final sin un solo reproche (534 bloques de 8192 en
uso: la intendencia devolvió la mesa como la encontró). El verdugo de
grupo ejecutó 34 sentencias por timeout y ningún huérfano le
sobrevivió.

El marcador: **118 de 476 exámenes aprobados por completo** (el examen
entero, con todos sus casos), y por dentro **530 veredictos TPASS**
individuales contra 1737 TFAIL, 225 TBROK y 38 TCONF. Para calibrar:
el pleno 13 — mismo kernel, mesa enferma — aprobó 86; entre el 13 y el
15 no se perdió NI UN examen aprobado y se ganaron 32. Las curas no
rompieron nada; solo destaparon.

Lo que el acta dice de nosotros, por categorías de fallo:

| Categoría | Exámenes (aprox.) | La verdad que señala |
|-----------|------------------:|----------------------|
| Identidad: `getpwnam("nobody")`, uids | ~29 | Aquí todos somos root y no hay `/etc/passwd`: no hay a quién degradarse. |
| `/proc` de verdad (`/proc/sys/*`, `/proc/self/*`) | ~23 | Nuestro /proc tiene dos archivos; los jueces piden `pid_max`, `status`, `lease-break-time`... |
| ENOSYS honestos: sockets, mkfifo, epoll... | ~40 | Superficie que no existe: AF_UNIX, FIFOs, inotify. Deuda declarada, no mentida. |
| Timeouts: job control y relojes | 34 | `waitpid` con WUNTRACED espera un SIGSTOP que no sabemos dar; OFD locks (fcntl 38), `clock_nanosleep` fino, leap seconds. |
| `needs_device`: un disco de prácticas propio | ~41 | El arnés quiere crear una imagen de loop device: ni loop ni espacio para regalárselo. |
| `LTP_IPC_PATH` / SysV IPC | 5 | shm/sem/msg de System V: no existen. |
| Config del kernel (`/proc/config.gz`) | — | Cientos de avisos TINFO; fatal solo donde el examen la exige. |
| Violaciones de segmento | 3 | Tres exámenes mueren con SIGSEGV dentro de su propio andamiaje: duelen y están anotados. |

La lectura honesta: LTP no mide "cuánto POSIX tienes" sino *cuánto
Linux eres*, y K OS es deliberadamente poco Linux — sin usuarios, sin
SysV IPC, sin sockets de dominio, sin job control todavía. Los 118
aprobados son las syscalls que este libro construyó de verdad: open,
read, write, lseek, fork, los stat, los pipes, rename, rmdir, mmap,
brk, las máscaras de señales, los tiempos. Para un kernel de 44
capítulos que arrancó imprimiendo una K por la UART, sentarse ante la
báscula del kernel de Linux y salir con el disco intacto y 530 TPASS
es el acta que queríamos firmar.

Y la factura pedagógica del tribunal completo, en una línea cada una:
cinco caracteres de tmpdir decapitaron 476 exámenes; la página de
resultados exigió MAP_SHARED; /proc/meminfo abrió la puerta; el disco
es un consumible que se fumiga, se agranda y se barre; los verdugos
miopes crían huérfanos inmortales; y un flag ignorado escribió encima
de la mesa. Seis facturas: ninguna la habría encontrado un test
escrito por nosotros.

## Pruébalo

```sh
# en el Mac: lib de LTP + subconjunto de syscalls (ver scripts/)
./configure --host=aarch64-unknown-linux-musl CC=... LDFLAGS=-static
make -C lib && make -C testcases/kernel/syscalls/open ...
make run
K$ /host/bash /host/ltp/run.sh     # el runner fumiga entre exámenes
K$ aga                             # la lupa: agentes, estados, syscalls
```

## Ejercicios

- **43.1** Un /proc de verdad: `self/`, `[pid]/status`, `mounts` desde
  la tabla del cap. 29. df dejaría de inventar.
- **43.2** Rutas de más de 32 bytes: el protocolo PATH_ARG del cap. 38
  ya sabe trocear; generalizarlo es pagar la deuda más vieja del VFS.
- **43.3** Write-back del mmap con archivo: msync que escriba de
  verdad, y el mundo de los editores que mapean sus archivos se abre.
- **43.4** La lupa merece una cara: un `top` de la casa sobre el
  volcado forense — refresco periódico, delta de syscalls, y la
  columna que delate al próximo inmortal.
