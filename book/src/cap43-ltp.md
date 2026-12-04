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
juez se quedó sin mesa. `make redisk` entre plenos; un tribunal de
verdad necesita intendencia.

## El acta

<!-- MARCADOR-LTP: se rellena con el acta final -->

## Pruébalo

```sh
# en el Mac: lib de LTP + subconjunto de syscalls (ver scripts/)
./configure --host=aarch64-unknown-linux-musl CC=... LDFLAGS=-static
make -C lib && make -C testcases/kernel/syscalls/open ...
make run
K$ /host/bash /host/ltp/run.sh
```

## Ejercicios

- **43.1** Un /proc de verdad: `self/`, `[pid]/status`, `mounts` desde
  la tabla del cap. 29. df dejaría de inventar.
- **43.2** Rutas de más de 32 bytes: el protocolo PATH_ARG del cap. 38
  ya sabe trocear; generalizarlo es pagar la deuda más vieja del VFS.
- **43.3** Write-back del mmap con archivo: msync que escriba de
  verdad, y el mundo de los editores que mapean sus archivos se abre.
