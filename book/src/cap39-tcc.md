# tcc: un compilador de C dentro de K OS

Después de hospedar a binutils entero, la siguiente pregunta se hacía
sola: ¿puede K OS **compilar**? No ejecutar binarios compilados fuera —
eso ya es rutina — sino albergar al compilador mismo: que un `.c` entre
y un ELF que corre salga, sin que ningún byte toque el Mac más que de
pasada por el 9p.

El candidato era obvio. **tcc**, el Tiny C Compiler de Fabrice
Bellard, nació de un concurso de código ofuscado (OTCC cabía en 2048
bytes) y creció hasta ser un C99 completo con ensamblador, enlazador y
hasta un modo JIT — en un binario que aquí pesa **258 KB**: menos que
nuestro `nm`. Un compilador entero más pequeño que la herramienta que
lista símbolos. Y con soporte aarch64 desde 2015.

## 39.1 El empaquetado: tres cintas aislantes

Cross-compilar tcc en el Mac tuvo su liturgia (el `configure` decide el
target con `uname` y había que gritarle "Linux"; `libtcc1.a` lo compila
el propio tcc recién nacido — que es un binario aarch64 y en el Mac no
corre: el huevo y la gallina de todo bootstrap, resuelto compilándolo
con el gcc de musl). Pero lo interesante fue casar un compilador de
2017 con una libc y un gcc de 2025. Tres cintas aislantes, todas sobre
las copias desplegadas en `/host`, todas en `scripts/mktcc.sh`:

1. **`__builtin_va_list`**: musl declara `typedef __builtin_va_list
   va_list;` confiando en que todo compilador trae ese tipo. tcc 0.9.27
   no. Se lo definimos en `bits/alltypes.h`: la struct AAPCS64 de cinco
   campos, la de verdad.
2. **Las relocaciones nuevas**: al enlazar contra la `libc.a` de musl,
   tcc moría con `Unknown relocation type: 286`. El GCC 15 que compiló
   musl emite la familia `LDST*_ABS_LO12_NC` — posterior al tcc 0.9.27.
   Cinco `case` en `arm64-link.c` del enlazador de tcc: el imm12 del
   LDR/STR, escalado por el tamaño del acceso. Un compilador congelado
   en 2017 leyendo objetos de 2025: el ELF es un idioma vivo.
3. **`va_start`**: el `stdarg.h` de musl expande a
   `__builtin_va_start`, y los builtins arm64 de tcc se llaman
   `__va_start`/`__va_arg`. Un `#ifdef __TINYC__` en el stdarg
   desplegado y las dos familias conviven.

Con eso, el momento:

```text
K$ /host/tcc /host/hola.c -o /host/hola4
K$ /host/hola4
hola desde un binario compilado DENTRO de K OS
```

Y la prueba de fuego pequeña: tcc compiló el `posix.c` del capítulo 38
— quinientas líneas con stat, symlinks, O_APPEND y siestas medidas — y
el binario **aprobó las veintiocho pruebas**. Un compilador distinto,
los mismos resultados: el contrato POSIX de la casa tiene ya dos
clientes compiladores.

## 39.2 El JIT que no pudo ser

tcc trae `-run`: compilar a memoria y saltar, sin archivo intermedio.
En K OS muere en el acto — y la autopsia es doctrina de la casa:

```text
[kernel] agente 19 abatido: acceso a sysreg atrapado (ESR=0x62...)
```

Antes de saltar a su código recién escrito, tcc limpia las cachés de
instrucciones (`DC CVAU`/`IC IVAU` — en ARM la caché de datos y la de
instrucciones no se hablan solas). Linux deja a EL0 hacer ese
mantenimiento (`SCTLR_EL1.UCI=1`); nuestro kernel no abre esa puerta.
Y si la abriera, tcc chocaría con el segundo cerrojo: desde el
capítulo 32, **W+X es irrepresentable** — no existen permisos
"escribible y ejecutable" en nuestras tablas, y el `mprotect` que
contesta 0 es decorativo. Un JIT necesita exactamente lo que este
kernel decidió no dar. No es un bug: es la tesis, mordiendo. (El
camino legal — un `mprotect` real que transicione RW→RX con limpieza
de caché en el kernel — queda de ejercicio con todas sus letras.)

## 39.3 La autocompilación y el misterio del byte 8192

El plato fuerte: tcc es famoso por compilarse a sí mismo en un
parpadeo. El fuente entero (`-DONE_SOURCE`) vive en `/host/tcc-src`.
Primer intento:

```text
/host/tcc-src/tcc.h:278: error: #endif expected
```

¿Un error de preprocesador en un archivo que gcc traga sin pestañear?
La línea 278 termina en el byte **8245**. El buffer de lectura de tcc
mide **8192**. Y mirando atrás: el error de la primera tarde
(`alltypes.h:334: ';' expected`) también caía recién cruzado el 8192 —
la cinta de `__builtin_va_list` lo "arregló" solo porque desplazó la
frontera a terreno benigno. Dos errores distintos, misma geografía:
**algo se rompe en la segunda recarga del buffer**.

¿El 9p corrompe? Un programa de contraste (`readcheck`: lee en trozos
de 8192 y suma) dio checksums **idénticos byte a byte** al Mac. El
transporte era inocente. Segunda salida del strace de la casa,
armado ahora para tcc:

```text
openat(".../tcc.h") = 4
read(4, ..., 8192) = 8192
   ... dieciséis openat/read/close de headers anidados ...
read(4, ..., 8192) = 0        ← ¿¿EOF a los 8192 de un archivo de 56087??
```

Ahí está. Entre la primera lectura de `tcc.h` y la segunda, tcc abrió
una cascada de includes anidados. Y la **tabla de rutas del ninep**
(cap. 36) tiene — tenía — dieciséis huecos que se reciclan en círculo.
El slot de `tcc.h` fue reciclado para `dlfcn.h`; cuando el VFS pidió
"lee el id 3 desde el offset 8192", el ninep caminó hasta *otro
archivo* — uno de 803 bytes — y contestó, con toda honestidad, EOF.

El capítulo 36 lo dejó escrito: *"el caché de fids queda de ejercicio
para el lector"*. La deuda venció aquí. Binutils nunca tuvo más de
quince rutas en vuelo; el árbol de includes de un compilador, sí. La
lección para la colección: **una tabla que recicla a espaldas de sus
acreedores no es un caché — es una rifa**.

El pago, con intereses:

- `LOOKUP` gana un bit de **retención**: "este id acabará en un fd".
- El contrato FS gana **`FFORGET`**: cuando el último fd de un id se
  cierra, el VFS se lo cuenta al FS (a ext2 le da igual — sus ids son
  inodos, eternos; al ninep le va la vida).
- La tabla crece a 80 slots y **solo recicla slots sin fds vivos**. El
  bucle de follow del VFS retiene únicamente el destino final, nunca
  los symlinks intermedios del camino.

## 39.4 Bootstrap: el punto fijo

Con los ids ya honestos, la autocompilación entera:

```text
K$ /host/tcc -DONE_SOURCE=1 -DTCC_TARGET_ARM64 -o /host/tcc2 /host/tcc-src/tcc.c
K$ /host/tcc2 /host/hola.c -o /host/hola5
K$ /host/hola5
hola desde un binario compilado DENTRO de K OS
```

tcc compiló a tcc, y el hijo compila. Pero la ceremonia clásica del
bootstrap — la de *Reflections on Trusting Trust* — pide más: que la
cadena converja. Tercera generación:

```text
$ cmp tcc2 tcc3
tcc2 tcc3 differ: char 153
```

¡¿Difieren?! Veinte bytes de 452.136 — y los veinte cuentan una
historia: son la cadena `.interp`. El tcc compilado en el Mac traía
cocido `/lib/ld-linux-aarch64.so.1` (el default de su `tcc.h`); el
`config.h` del fuente desplegado dice `/lib/ld-musl-aarch64.so.1`. No
es el código generado: es **configuración heredada de padres
distintos**. (Que ambos binarios corran idénticos en K OS es su propia
moraleja: nuestro cargador ignora el `.interp` por completo — aquí no
hay enlazador dinámico al que invocar.)

La generación siguiente zanja la cuestión, porque tcc3 y tcc4 ya
tienen el mismo padre espiritual:

```text
K$ /host/tcc3 -DONE_SOURCE=1 -DTCC_TARGET_ARM64 -o /host/tcc4 /host/tcc-src/tcc.c
$ cmp tcc3 tcc4 && echo PUNTO FIJO
PUNTO FIJO
```

**452.136 bytes, bit a bit.** El compilador que vive en K OS produce
un compilador idéntico a sí mismo. La cadena convergió; desde aquí,
las generaciones son indistinguibles. Ken Thompson advertía que en ese
punto fijo puede esconderse cualquier cosa — nosotros, más modestos,
celebramos que exista.

```mermaid
flowchart LR
    GCC[gcc del Mac] -->|compila| T1[tcc]
    T1 -->|"en K OS"| T2[tcc2]
    T2 -->|"en K OS"| T3[tcc3]
    T3 -->|"en K OS"| T4[tcc4]
    T2 -.-|"≠ 20 bytes: .interp"| T3
    T3 ===|"idénticos bit a bit"| T4
```

## 39.5 La cuenta

¿Qué costó hospedar un compilador? En el kernel, **casi nada**: el
silencio para `mremap` (musl trae su propio plan B) — todo lo demás ya
estaba pagado por los capítulos 37 y 38. El gasto real fue de
*empaquetador* (tres cintas aislantes entre épocas: 2017 ↔ 2025) y una
deuda propia que venció (`FFORGET`). Esa es quizá la medida más
honesta de madurez de la ventanilla POSIX: el programa más exigente
hasta la fecha no pidió ni una syscall nueva.

## 39.6 Ejercicios

1. **`mremap` de verdad.** musl lo usa para agrandar buffers de
   `realloc`; hoy le contestamos ENOSYS y copia. Impleméntalo en el
   puente (pista: mapear páginas nuevas y copiar es legal — la gracia
   es NO copiar cuando hay hueco virtual contiguo).
2. **El JIT legal.** Abre `SCTLR_EL1.UCI` a EL0, y dale a `mprotect`
   una transición RW→RX honesta (con `IC IVAU` desde el kernel). Haz
   funcionar `tcc -run` sin representar W+X jamás. Es el ejercicio
   más bonito del libro y lo sabes.
3. **`cc` de la casa.** Monta `/host/tcc` como `/bin/cc` (el mount
   table del cap. 29 sabe cómo) y haz que el `sh` encuentre
   compilador en el PATH. K OS con `cc` de serie.
4. **La cuarta generación con testigo.** Reproduce el punto fijo pero
   compara DENTRO de K OS: te hará falta un `cmp(1)` — que puedes
   compilar con tcc, claro.
