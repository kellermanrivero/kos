# libc-test: el tribunal de musl

Hasta ahora los jueces eran conocidos: nuestro examen `posix(1)` (28
preguntas que escribimos nosotros — un juez que cena en casa), e2fsck,
y la prueba suprema de que bash y tcc y coreutils *funcionan*. El
lector hizo entonces la pregunta incómoda: *¿cuántas llamadas POSIX
están bien implementadas, cuántas no? ¿No hay una suite estándar?*

La hay. Varias. Y la encargada de abrir fuego es **libc-test**: la
suite de la propia musl, 148 exámenes que la libc que embarcamos usa
para juzgarse a sí misma. Si K OS finge bien ser Linux, la suite de
musl debería correr *dentro de K OS* y aprobar. Donde suspenda, o el
puente miente, o falta una syscall, o — spoiler — llevamos cuarenta
capítulos con un bug que nadie había pisado.

## El verdugo pide tres cosas

libc-test no se ejecuta a pelo: cada examen corre bajo `runtest`, un
verdugo con cronómetro — forkea al examinado, espera cinco segundos, y
si no termina lo mata y anota "timed out". Ochenta líneas de C que
resultaron ser un examen en sí mismas, porque piden:

1. **`sigtimedwait`** (syscall 137): esperar SIGCHLD con plazo. No
   existía.
2. **SIGCHLD de verdad**: nadie lo enviaba. Desde el cap. 14 las
   señales funcionan — pero el PEA jamás avisó a un padre de que su
   hijo murió, porque `wait4` aparca y no necesita señal. El estándar
   dice otra cosa, y ahora el PEA la cumple (con el conjunto "ignorar
   por defecto" ya en su sitio: sin él, repartir SIGCHLD habría sido
   una masacre de padres inocentes).
3. **`sigprocmask` de verdad.** Esta es la gorda: desde el cap. 14, el
   135 contestaba `0` sin máscaras. `runtest` BLOQUEA SIGCHLD antes de
   forkear, y sin bloqueo real la señal se entrega al handler en vez
   de quedar pendiente para `sigtimedwait`. Así que las máscaras se
   volvieron reales: bit en el Agent, `post()` que no ejecuta
   sentencias sobre señales bloqueadas, entrega que respeta la
   máscara, herencia en fork, supervivencia en exec. Y el stub del
   carril rápido quedó **desalojado el mismo día** — segunda ejecución
   de la doctrina del cap. 38: dos despachadores, una verdad.

De regalo cayeron `sigpending`, `sigsuspend` (con la liturgia fina: el
handler corre bajo la máscara temporal y es `sigreturn` quien repone
la original — la máscara viaja ahora dentro del marco de señal, como
en Linux), y la señal en curso queda bloqueada durante su propio
handler, como manda el estándar.

## La trampa del bit 16

Primer pleno del tribunal: **148 exámenes, cero aprobados**. Todos con
el mismo síntoma — `sigtimedwait` agota el plazo, el verdugo intenta
matar a un hijo que ya murió solo ("No such process"), y el acta sale
manchada.

La causa es un clásico del ABI que merece su párrafo: en el `sigset_t`
de Linux, **la señal N vive en el bit N−1**. Los conjuntos de señales
son 1-indexados. musl enciende el bit 16 para SIGCHLD (señal 17);
nuestro kernel, que usa el bit N por dentro (así `trailing_zeros` ES
el número de señal), miraba el bit 17. Nunca se encontraron. La
conversión vive ahora en la frontera del ABI — dos funciones de una
línea — y el interior no se enteró de nada.

Segundo pleno: 46 aprobados... y el bucle muerto a mitad, porque
`wordexp` lanza `/bin/sh` y ese hijo heredó el stdin del bucle: **se
comió el manifiesto de exámenes por la entrada estándar**. Tercera
aparición del incidente `wc` (caps. 29 y 36). Desde entonces, cada
examen recibe su stdin de un archivo vacío, y la doctrina ya tiene
nombre: *a un proceso desconocido no se le presta el stdin*.

## Lo que el tribunal cobró

Cada pleno produjo una lista de reparaciones. Las mayores:

- **El /dev mínimo.** `stat("/dev/null")` devolvía ENOENT — no había
  `/dev`. Ahora `null`, `zero` y `tty` existen como *marcadores* en la
  tabla de descriptores del VFS, igual que la consola: no hay archivo
  detrás, solo semántica (null traga y da EOF; zero mana ceros; tty ES
  la consola). Y la primera versión no funcionó por una barra: las
  rutas normalizadas de la casa van sin `/` inicial desde el cap. 16,
  y `b"/dev/null"` no casa con `b"dev/null"`.
- **Locks de `fcntl`** (F_GETLK/F_SETLK/F_SETLKW), de archivo entero:
  POSIX pide rangos de bytes; esta casa concede el archivo completo y
  lo confiesa — en un sistema de un usuario la diferencia es
  académica. Mueren con su dueño, como manda el estándar.
- **El tiempo de los archivos.** `utimensat` era un `=> 0` desde el
  cap. 40. Ahora ext2 estampa mtime/ctime en cada escritura (con
  `TIME_NOW`, el reloj de pared que el kernel presta a los agentes),
  `stat` cuenta atime y mtime de verdad, y el 9p deja que el Mac lleve
  el reloj. La primera versión llevaba UN solo tiempo y el tribunal la
  tumbó: atime y mtime se fijan por separado, y hubo que llevar los
  dos por toda la cadena.
- **`vfork` y `posix_spawn` por equivalencia legal.** musl los teje
  con `clone(CLONE_VM|CLONE_VFORK|SIGCHLD)` — exactamente `0x4111`. Y
  POSIX permite que vfork se comporte como fork. Ese flag exacto
  recibe ahora un fork con copia (el hijo va a hacer exec o exit
  enseguida; su pila clonada lleva la función que debe ejecutar, y el
  cargador la respeta). Cuatro exámenes pagados con un párrafo del
  estándar. Cualquier OTRO clone con CLONE_VM sigue siendo ENOSYS
  honesto: un hilo fingido con fork es corrupción silenciosa.
- **`sh -c` civilizado**: popen() y system() invocan `/bin/sh -c`, y
  nuestro sh de 200 líneas no sabía ni `-c`. Ahora sabe — y `exit N`
  devuelve N, y `kill -9 $$` se suicida de verdad ($$ incluido),
  porque el examen de vfork lo exige.
- **La muerte por señal, bien contada**: todo difunto parecía un
  `exit(128+sig)` educado. Ahora la causa viaja en el PROC_EXIT y
  `wait4` fabrica un wstatus con WIFSIGNALED de verdad.
- **`sigaltstack`**, completo: pila de emergencia, SA_ONSTACK en la
  entrega, SS_ONSTACK visible desde dentro del handler, y el estado
  anterior viajando en el marco de señal para que el anidamiento no lo
  rompa.
- Y la cosecha de una línea: `setitimer`/`alarm` (un SIGALRM de verdad
  colgado del tick del cap. 27), `ppoll` (que es como musl teje
  `pause()` en aarch64), `truncate` por ruta, `sched_getaffinity` (los
  4 cores del cap. 19 — `nproc` dice 4 por esto), `times`, `setsid`,
  y un `statfs` cuyos números por fin pasan un control de cordura
  (el f_namelen llevaba desde el cap. 38 en un offset fantasma que
  `df` nunca delató).

## Los dos hallazgos que valen la suite entera

**Uno.** `tls_init` juró que `__thread int x = 23` valía 0. No es un
test exótico: es que **el TLS inicializado llevaba cuarenta capítulos
a ceros**. musl localiza su segmento PT_TLS leyendo `AT_PHDR` del
auxv... y nuestro auxv no lo llevaba. errno funcionaba (empieza en 0),
los buffers de stdio funcionaban (se inicializan en runtime), así que
nadie lo pisó jamás — hasta que un examen preguntó por un valor
inicial distinto de cero. Ahora el cargador del PEA (y el génesis del
cap. 7) publican AT_PHDR/AT_PHENT/AT_PHNUM, y el TLS nace con sus
valores. El bug más viejo cazado por el tribunal: estaba desde el
capítulo 9.

**Dos.** `malloc-brk-fail` agota la memoria a propósito y espera un
ENOMEM civilizado. Recibió esto:

```text
[kernel] *** PANIC ***
[kernel] sin marcos para el agente
```

**Un proceso de usuario podía tumbar el kernel entero pidiendo
memoria.** El `alloc_map` del espacio de direcciones hacía `.expect()`
donde debía devolver un error. Ahora `mmap` y `brk` contestan ENOMEM,
musl lo traduce, `malloc` devuelve NULL, y el programa decide — que es
exactamente la cadena de responsabilidad que POSIX dibuja. En el
arranque, quedarse sin marcos sigue siendo pánico legítimo: ahí no hay
nadie a quien devolverle el error.

## El marcador

Tras siete plenos, el acta final del tribunal de musl, corriendo
entero dentro de K OS (141 exámenes; los 7 de carga dinámica quedan
fuera — un OS solo-estático no es un suspenso, es una decisión del
cap. 32):

**104 aprobados, 37 suspensos** — y cada suspenso con su categoría,
porque un marcador sin desglose es propaganda:

| Categoría | Cuántos | Veredicto |
|---|---|---|
| **Hilos** (pthread_*, sem_init, tls con hilos, raise-race...) | ~20 | La frontera honesta: `pthread_create` recibe ENOSYS limpio. Los hilos son LA deuda grande que queda. |
| **musl heredado** (strptime %s/%z, strtold, mntent, regex con backrefs ×2) | 6 | Userspace puro: el mismo binario falla igual sobre Linux. No es el kernel. |
| **SysV IPC** (msgget/semget/shmget) | 3 | El museo de IPC de los 70. Ejercicio para quien lo quiera — esta casa ya tiene mensajes. |
| **Shell adulto** (popen 2ª parte, wordexp) | 2 | Piden `read`, `test`, `&&` en /bin/sh. Tenemos bash en /host; enlazarlo como /bin/sh es el ejercicio 42.3. |
| **MAP_SHARED** (sem_open, sem_close-unmap) | 2 | Memoria compartida por archivo: pariente de los hilos. |
| **Los límites son mentira** (rlimit-open-files, pthread_atfork) | 2 | getrlimit dice "infinito" y setrlimit asiente sin apuntar. Confesado desde el cap. 37. |
| **sockets POSIX** | 1 | La red existe (caps. 17–27) pero habla el protocolo de agentes. El puente socket() → NET es una etapa entera. |
| **mmap ansioso** (malloc-brk-fail) | 1 | Ya no tumba el kernel, pero K OS no promete memoria que no tiene: sin overcommit, la mitad del examen no aplica. |
| **ext2 y el año 2106** (utime) | 1 | El examen pone un mtime de 1<<32 segundos; los timestamps de ext2 son de 32 bits. Linux con ext2 clásico suspende igual. |

Léelo al revés y es más informativo: **de los 37 suspensos, cero son
mentiras del puente**. Son hilos que no existen (y lo dicen), rasgos
que musl no trae, subsistemas enteros aún no construidos, y dos
límites físicos confesados. La ventanilla POSIX que existe, dice la
verdad.

## Pruébalo

```sh
# en el Mac: compilar la suite (estática, cross)
cd libc-test && cp config.mak.def config.mak   # CC=aarch64-...-musl-gcc
make $(ls src/{functional,regression}/*.c | sed 's/\.c$/-static.exe/')
# desplegar en ~/.kos/hostshare/lt con man.txt (ver scripts del repo)
make run
K$ /host/bash /host/lt/run.sh
```

## Ejercicios

- **42.1** Hilos. El grande. `clone(CLONE_VM)` con dominio compartido,
  futex, TPIDR por hilo. Quien lo pague cobra ~20 exámenes de golpe.
- **42.2** SysV IPC: msgget/semget/shmget sobre un agente nuevo. El
  shm necesita además el 42.4.
- **42.3** bash como `/bin/sh` (o un sh con `read`, `test` y `&&`):
  popen y wordexp enteros.
- **42.4** MAP_SHARED: marcos compartidos entre dominios con nombre de
  archivo. Desbloquea sem_open.
- **42.5** RLIMIT_NOFILE de verdad: un límite por proceso que el VFS
  consulte. El primer límite que deje de ser mentira.
