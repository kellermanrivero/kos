# Capítulo 37 — binutils entero: el examen sorpresa

Treinta y seis capítulos construyendo un POSIX de incógnito, y todos
los examinadores eran nuestros: programas C escritos para este libro,
que piden exactamente lo que sabemos dar. Este capítulo trae el
tribunal externo: **GNU binutils 2.44 completo** — `as`, `ld`, `nm`,
`objdump`, `readelf`, `strings`, `size`, `strip`, `ar`, `objcopy`,
`addr2line` — compilado estático contra musl y soltado dentro de K OS
sin tocar una línea suya. La pregunta del capítulo es la que propuso
el título: *qué funciona y qué no*.

## 37.1 El montaje: la temporada virtio cobra su renta

El plan de despliegue es una sola frase gracias al cap. 36: se compila
en el Mac (`configure --host=aarch64-unknown-linux-musl LDFLAGS=--static`),
se copian los once binarios a `target/hostshare/bin/`, y ya están en
`/host/bin` dentro de K OS. Sin initramfs nuevo, sin imágenes de
disco, sin reiniciar nada. Y el instrumento de medida también estaba
listo desde el cap. 7: el puente **loguea cada syscall desconocida**,
así que el catálogo de carencias se escribe solo en la consola serie.

Hubo que agrandar la maquinaria de exec, eso sí: el buffer del
cargador del PEA pasó de 512 KB a 16 MB (un `ld` estático pesa 3.8),
la tabla de unión de páginas de 512 a 4096 entradas — ahora estática,
que 96 KB no caben en una pila — y la pila inicial de cada proceso a
256 KB, porque BFD recursa a gusto. Tres números, cero diseño nuevo.

## 37.2 Primer asalto: binutils entero se queda mudo

```
[kernel] syscall Linux no implementada: 65 (readv) ×∞
```

La primera ejecución de `size` escupió un torrente: **readv**. La
lección más valiosa del capítulo: el stdio de musl lee *todo* por
`readv` (un `fread` son dos iovecs), y en 36 capítulos jamás lo
notamos porque nuestros programas leen con `read(2)` crudo. Los
exámenes que escribes tú solo preguntan lo que tú sabes. Veinte líneas
después (el gemelo de `writev`), más dos stubs honestos — `getrlimit`
y `prlimit64` contestan RLIM_INFINITY, porque aquí de verdad no hay
límites — el tribunal empezó a dictar sentencias:

```
K$ /host/bin/size /bin/hello
   text    data     bss     dec     hex filename
  25848     632    1664   28144    6df0 /bin/hello
K$ /host/bin/nm /bin/hello | wc
    142     426    4439
```

`readelf -h`, `objdump -f`, `strings | wc`: todos a la primera. Las
migajas restantes se stubbean con la conciencia tranquila:
`readlinkat` → ENOENT (no hay symlinks), `fchmodat` → 0 (el `ld` hace
`chmod +x` y aquí los permisos son decorativos), `umask` → 022,
`getrusage` → 144 bytes de ceros.

## 37.3 La corona: un binario nace dentro de K OS

```
K$ /host/bin/as /host/hola.s -o /host/hola.o
K$ /host/bin/ld /host/hola.o -o /host/hola
K$ /host/hola
hola desde un binario nacido en K OS
K$ /host/bin/objdump -d /host/hola
  400090:	d2800ba8 	mov	x8, #0x5d    // #93
  400094:	d4000001 	svc	#0x0
```

Léelo otra vez: el ensamblador de GNU corrió como agente POSIX de
K OS, escribió `hola.o` *a través del agente 9p en el disco del Mac*,
el enlazador lo convirtió en ejecutable, el PEA cargó al recién nacido
y el recién nacido habló. Y después `objdump` lo desensambló — dentro
del mismo sistema. Para ensamblar, K OS es autosuficiente.

## 37.4 Las dos cicatrices

**El zombie eterno.** El primer `hola` imprimió su frase... y el shell
no volvió jamás. El desensamblado de arriba contiene al culpable: `svc
93`. El despachador *nativo* de K OS reclama el 93 como su exit
histórico — es anterior al puente POSIX (cap. 7) — y mataba al agente
**sin avisar al PEA**: sin zombie, sin `wait4` despierto, padre
esperando para siempre. ¿Cómo sobrevivió 37 capítulos? Porque musl
sale por `exit_group` (94), que va al puente. Ningún binario de este
libro había usado el 93 crudo... hasta el primero que no escribimos
nosotros. El examen externo encuentra los pasillos que tu propia casa
nunca pisa.

**La consola muda.** Un arranque de cada dos, el eco del teclado se
congelaba a mitad de línea. La familia ya es conocida (caps. 17 y 32):
el tty es de la era *pre-doctrina* y dormía sin mirar el FIFO de la
UART ni armar despertador; los 16 MB nuevos del PEA cambiaron el
timing del arranque y la ventana de wakeup perdido encontró su
rendija — otra vez. El arreglo es la liturgia completa de la casa,
con 30 capítulos de retraso: drenar antes de dormir, alarma de 50 ms
por si acaso. La regla final se gana un corolario: *cuando adoptes una
doctrina, audita a los veteranos* — el driver más viejo era el único
sin cinturón.

## 37.5 El catálogo honesto

| Herramienta | Veredicto |
|---|---|
| `size`, `nm`, `strings`, `readelf`, `objdump` | funcionan, con tuberías y todo |
| `as`, `ld` | funcionan: el ciclo completo ensambla-enlaza-ejecuta |
| `strip`, `objcopy` | funcionan (`hola` strippeado corre; `-O binary` exacto) |
| `addr2line` | carga y contesta (sin DWARF que leer, contesta `??`) |
| `ar` | **se resiste**: `--version` y `t` van; crear un archivo muere con `invalid operation` de BFD, sin pedir ninguna syscall nueva |

Diez de once, y el undécimo es el ejercicio perfecto: no pide syscalls
que falten — el fallo vive en la conversación entre BFD y lo que
nuestro VFS contesta (¿un `fstat` con campos en cero? ¿un `lseek`
quisquilloso?). Quien lo cace, que mande la cicatriz.

La cuenta del kernel por hospedar a GNU entero: `readv` de verdad,
seis stubs de una línea, y un bug *propio* de 30 capítulos de
antigüedad que solo un binario ajeno podía destapar. Esa es la gracia
del examen sorpresa: no mide lo que construiste — mide lo que diste
por sentado.
