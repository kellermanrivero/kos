# Epílogo

Haz el viaje completo una vez más, con el dedo sobre el mapa:

`make run` → QEMU carga una imagen con cabecera Linux (cap. 1) → el
kernel lee el Device Tree (2), enciende GIC y timer (3), levanta el MMU y
se muda a la mitad alta (4) → nacen los agentes (5) y sus mailboxes (6) →
el boot image puebla el sistema: PEA, VFS, tty, ramfs, silo, blk, ext2
(7–10) → init lanza el shell (9) → tecleas `cat /disk/README` y cinco
dominios de protección conversan para traerte 130 bytes de un disco
VirtIO (10). Y si un actor se estrella, un supervisor lo reencarna (11).

Un microkernel de agentes, en Rust, con un POSIX de incógnito encima. El
repositorio y este libro son la misma cosa; el `git log` es el índice.

## Lo que K OS es

- **Un kernel pequeño de verdad**: planificador, dominios, mailboxes,
  IRQ-como-mensaje, el puente POSIX. Todo lo demás — archivos, discos,
  consola, procesos, supervisión — es espacio de usuario reiniciable.
- **Una demostración de la tesis de los actores**: cada pieza del sistema
  es un bucle `receive → actualizar estado → responder`. El `from`
  firmado por el kernel es toda la seguridad que el VFS necesita.
- **Un sistema honesto**: cada atajo está confesado en su capítulo, y
  casi todos los remedios son ejercicios de espacio de usuario.

## La lista honesta de lo que faltaba

Cuando este epílogo se escribió por primera vez, las ocho deudas de
abajo estaban vivas y el libro terminaba aquí. Los capítulos 12 a 19
las pagaron una por una — quedan tachadas, con el capítulo que las
saldó, porque un libro de sistemas debe enseñar también esto: las
listas de deuda técnica se escriben para ejecutarlas.

1. ~~**Copy-on-write en fork**~~ — pagada en el **capítulo 12** (y de
   regalo destapó el bug del TLS sin conmutar).
2. ~~**Pipes y herencia de descriptores**~~ — pagada en el **capítulo
   13**: tabla de fds por proceso, archivos abiertos con refcount, ring
   buffers con aparcamiento, y el recolector de agentes muertos.
3. ~~**Señales**~~ — pagada en el **capítulo 14**: handlers con sigpage
   (el vdso de bolsillo), muerte inmediata por defecto, y el Ctrl-C
   repartido por el PEA con genealogía. Queda EINTR como ejercicio.
4. ~~**Transferencia masiva de datos**~~ — pagada en el **capítulo 15**:
   grants encadenados a la MINIX, 340× medidos. Quedan de ejercicio el
   caché de bloques en ext2 y la escritura.
5. ~~**cwd y `cd`**~~ — pagada en el **capítulo 16**: el estado por dueño
   en el VFS, la normalización de rutas, y el porqué eterno de que `cd`
   sea un builtin.
6. ~~**virtio-net**~~ — pagada en el **capítulo 17**: dos virtqueues,
   ARP + IPv4 + UDP en el agente, y `dns example.com` contra tu resolver
   real. TCP queda como el ejercicio estrella.
7. ~~**SMP**~~ — pagada en el **capítulo 19**: PSCI, cuatro cores, el
   Big Kernel Lock del Linux 2.0, y `spin | spin | spin | spin`
   repartido por los cuatro — el modelo de actores escalando en vivo.
8. ~~**El silo adulto**~~ — pagada en el **capítulo 18**: desactivación
   LRU con almacén de estado, links que comparten destino, y el
   supervisor que sabe rendirse. Monitores y almacén externo quedan de
   ejercicio; la pregunta del driver-actor, abierta pero ya de
   ingeniería (§18.4).

## Las cicatrices, coleccionadas

Si solo te llevas una página del libro, que sea esta: los accesos
desalineados con el MMU apagado (2), las entradas de la tabla de vectores
que no caben en 128 bytes (3), el idle que se colaba en el round-robin y
hundió el IPC a 100 mensajes/s (6), los segmentos ELF que comparten
página (7), el `.bss` que cayó en una página ejecutable (8), el TLB que
recuerda el programa anterior tras exec (9), el dispositivo virtio
escondido en el último slot con su offset dentro de página (10), los
contadores que pisaron la carga útil del mensaje (11), el TPIDR_EL0
sin conmutar que dejó a cada proceso escribiendo su errno en el TLS de
otro — en silencio durante cinco capítulos (12), el READ aparcado de
un muerto comiéndose la siguiente línea del teclado (14), el wakeup
perdido del driver de red: la respuesta ya estaba en el anillo,
anunciada por una notificación que otro bucle se había tragado (17), y
el agente recién nacido que salía a EL0 con el candado gigante puesto,
congelando los cuatro cores con su primer syscall (19). Ningún manual
los cuenta; todos los sistemas reales los tienen.

## La lista nueva (también ejecutada)

Pagar deudas generó deudas nuevas — y los capítulos 20 a 24 también las
ejecutaron, una a una: ~~EINTR~~ (cap. 20: la danza de cancelación, sin
fantasmas ni bytes duplicados), ~~la escritura y el caché de bloques~~
(cap. 21: bitmaps, inodos nuevos, truncado real — con e2fsck de juez),
~~TCP~~ (cap. 22: un Apache de verdad contestó 200 OK), ~~monitores y
el almacén externo~~ (cap. 23: un actor que sobrevive al apagado de la
máquina), y ~~el grano fino medido~~ (cap. 24: −12% sin contención, y
la lección de que a veces el cuello de botella vive en una capa que no
es tuya).

## La lista tercera (ejecutada también, casi entera)

Porque siempre hay una — y los capítulos 25 a 30 la recorrieron:
~~SA_RESTART~~ (25: rebobinar el svc), ~~borrar y crear directorios~~
(26: el `+4` que separaba un ext2 de uno corrupto, cazado por el
juez), ~~retransmisión y RTT~~ (27: debutó contra una red rota de
verdad), ~~buzones por actor~~ (28: el DOWN por fin es un mensaje),
~~segundo disco y mount de verdad~~ (29: montar es dar nombre), y
~~migración de actores entre silos~~ (30: 48 bytes de mudanza).

Y los capítulos 31 y 32 fueron a por los dos señalados: ~~el
directorio de grains~~ (31: preguntar es colocar; la ubicación,
degradada a detalle) y ~~la mitad honesta del VM server~~ (32: el
cargador de exec emigró al PEA; el kernel ya no sabe deletrear ELF —
ni W+X).

## La temporada virtio (ejecutada entera)

Con el cargador fuera del kernel, tocaba demostrar la tesis en vivo:
que un driver nuevo es `cargo new` más una línea de manifiesto. Los
capítulos 33 a 36 la recorrieron completa: ~~virtio-rng~~ (33: el
driver de una tarde — y AT_RANDOM dejó de ser el timer disfrazado),
~~virtio-input~~ (34: el dispositivo que habla primero, y el driver
bilingüe legacy/modern), ~~virtio-gpu~~ (35: la pantalla se gobierna
por mensajes — y una K color óxido en el scanout) y ~~9p~~ (36: un
directorio del Mac montado en /host, y el veredicto de la historia:
cuando Bell Labs pensó los archivos hasta el final, le salieron
mensajes). Inventario total en el kernel: cuatro sondeos, cuatro
líneas de manifiesto, una syscall traducida.

Y el capítulo 37 trajo el tribunal externo: GNU binutils 2.44 entero,
estático, soltado en /host sin tocar una línea suya. Diez de once
herramientas funcionan — incluido el ciclo completo as → ld → ejecutar
un binario *nacido dentro de K OS* — al precio de un readv de verdad,
seis stubs de una línea, y dos cicatrices que solo un examen ajeno
podía encontrar: el exit nativo que mataba sin avisar al PEA (svc 93,
intacto desde el cap. 7) y el tty durmiendo sin cinturón. ~~`ar` se
resiste y queda de ejercicio~~ — se resistió un capítulo: el 38 lo
cazó con el strace de la casa (el carril rápido del cap. 24 contestaba
`fcntl` por el puente: dos despachadores, una verdad) y de paso pagó
la ventanilla POSIX completa: symlinks en tres sistemas de archivos,
rename, enlaces duros, pread, O_APPEND, un nanosleep que duerme de
verdad — y **once de once**: `ar` crea la biblioteca, `ld -lhola` la
enlaza, el binario corre.

Y el 39 cruzó la frontera que faltaba: **K OS compila**. tcc — 258 KB
de compilador — corre dentro, pasa el examen posix compilado por él
mismo, y se autocompila hasta el punto fijo: tcc3 y tcc4, nacidos
ambos dentro de K OS, son idénticos bit a bit. Por el camino venció
la deuda del fid cache del cap. 36 (la tabla que reciclaba ids con
fds vivos: `FFORGET` y retención), y el JIT de `-run` murió contra
la tesis del cap. 32 — W+X sigue siendo irrepresentable, y eso
también es una verificación.

El 40 sentó al tribunal popular: **GNU coreutils entero** — un binario
de 1.7 MB con cien nombres enlazados por symlinks, despachado por
argv[0]. `ls -l` pinta flechas, `sha256sum` coincide con el Mac,
`date` dice el día de hoy (el PL031 se lee al arrancar, como se lee
el DTB), `du` suma 854K exactos y `yes | head` muere en el silencio
del 141. Las facturas: la pila fija creció a 512 KB, la familia *at()
aprendió dirfd de verdad (el VFS recuerda la ruta de cada fd), rmdir
existió por fin, y st_ino dejó de ser cero — porque `du` deduplica
por ese par y veía el árbol entero como un solo archivo.

Y el 41 contestó la pregunta de un lector — *¿por qué no bash?* — de
la única manera que esta casa sabe: compilándolo. Bash 5.2 corre
dentro de K OS, con sus bucles, sus tuberías hacia coreutils, su
`${x^^}` y su fallback ENOEXEC regalándonos los scripts que el PEA no
sabe ejecutar. La distancia resultó ser una syscall y cuatro
cortesías: `pselect6` (la mentira confesada que readline necesitaba),
los `get[e]uid` que confirman que aquí todos somos root, un
`getpeername` que huele a `rsh`, y el termios que dejó de ser basura
con suerte para ser teatro con guion — destapando, de paso, el eco
doble que la suerte escondía. zsh queda de examen final: su editor
vive en modo raw, y ese modo aún no existe.

Y entonces el lector pidió jueces de verdad: *¿cuántas llamadas POSIX
están bien, cuántas no? ¿No hay una suite estándar?* Los capítulos 42
y 43 sentaron dos tribunales dentro de K OS — **libc-test**, la suite
de la propia musl, y **LTP**, la báscula del kernel de Linux — y
pagaron lo que los jueces cobraron: máscaras de señales de verdad (el
fin de la mentira más vieja del puente), sigtimedwait, sigaltstack,
locks de fcntl, /dev y /proc mínimos, tiempos de archivo reales,
MAP_SHARED, grupos de procesos, y el hallazgo que valía la suite
entera: el TLS inicializado llevaba cuarenta capítulos a ceros porque
el auxv no decía AT_PHDR. Y tres pánicos de OOM que cualquier proceso
podía provocar son hoy errno civilizados: el kernel ya no se tumba por
pedirle de más.

Y el 44 disolvió, a petición expresa y tras el mejor debate del libro
(¿corrutinas? ¿espacio de usuario? ¿por qué no?), el invariante
fundacional: **hilos de verdad** — ~80 líneas de mecanismo (la vista
prestada del dominio, el ASID del líder) y toda la política repartida
entre el puente, el VFS y el PEA. Cuatro hilos en cuatro cores
cuentan hasta 8000 bajo un mutex en 0.037 segundos, y el tribunal de
musl subió a **113 de 141**. La cicatriz del capítulo: el candado de
la lista de hilos que solo el kernel puede soltar — y que nuestro
segundo despachador no soltaba. Tres veces ya: dos despachadores, una
verdad.

Queda en pie, deliberadamente, lo que exige lo que un emulador no da:
la curva de `syscalls` en silicio real (24), y la otra mitad del VM
server — tablas de páginas y pagers en espacio de usuario, la tesis
de MINIX con todas sus consecuencias. Cuarenta y cinco capítulos de
herramientas esperan a quien la intente.

Gracias por llegar hasta aquí. Ahora rompe algo y arréglalo: es tuyo.
