# bash: el shell de los demás

Este capítulo nació de una pregunta del lector, hecha con toda la mala
intención del mundo: *¿por qué no bash? ¿O zsh? Alguno de esos shells
populares.*

Hay dos respuestas, y las dos son verdad.

La respuesta de doctrina: el `sh` de doscientas líneas del capítulo 9 no
está ahí porque no supiéramos descargar bash. Está ahí porque **escribir
un shell es la manera de entender qué le pide un shell al sistema** —
fork, exec, wait, dup, el prompt que vuelve. Es la doctrina de MINIX:
la herramienta didáctica se escribe, la herramienta de producción se
importa. Cuarenta capítulos después, el `sh` de la casa ya enseñó todo
lo que tenía que enseñar.

La respuesta de calendario: hasta hace tres capítulos, bash era
**imposible**. Necesita `fcntl` de verdad (cap. 38), pilas que aguanten
sus buffers (cap. 40), tuberías (13), señales (14), `getdents` (8),
`dup3` (13), un montón de syscalls que durante años contestamos con
mentiras de una línea o no contestamos en absoluto. Bash no es un
programa: es una auditoría.

Y en esta casa las auditorías no se discuten. Se convocan.

## Dos peleas con GCC 15, ninguna con bash

Compilar bash 5.2.37 estático para `aarch64-unknown-linux-musl` falló
dos veces, y las dos culpas fueron del *presente*, no del pasado:

- **C23 es el dialecto por defecto de GCC 15**, y en C23 `f()` declara
  una función de *cero argumentos*. Bash todavía escribe prototipos
  K&R de 1989 (`static int is_arrayvar_builtin ();`). Remedio:
  `-std=gnu17` — pedirle al compilador que hable el dialecto viejo.
- El termcap embebido de bash llama a `write()` sin `#include
  <unistd.h>`. Eso fue un aviso durante treinta años; hoy es un error.
  Remedio: `-Wno-error=implicit-function-declaration`.

Moraleja para el lector que porte software antiguo: los fósiles no se
rompen solos — los rompe el suelo nuevo. El guion completo está en
`scripts/mkbash.sh`; el resultado, 1.1 MB estáticos en `/host/bash`.

## La autopsia del primer arranque

Se suelta en `/host` y se ejecuta. Esto es, literalmente, lo que pasó:

```text
K$ /host/bash --norc
[kernel] syscall Linux no implementada: 174 (getuid) del agente 19
[kernel] syscall Linux no implementada: 176 (getgid) del agente 19
[kernel] syscall Linux no implementada: 175 (geteuid) del agente 19
[kernel] syscall Linux no implementada: 177 (getegid) del agente 19
bash: initialize_job_control: no job control in background: ...
bash-5.2$ [kernel] syscall Linux no implementada: 72 (?) del agente 19
exit
K$
```

Léelo despacio, porque es un diagnóstico perfecto en siete líneas:

1. Bash pregunta **quién es** (`getuid`, `geteuid`, `getgid`,
   `getegid`). El ENOSYS no lo mata: asume lo que puede y sigue.
2. Intenta montar el **job control** y fracasa — nuestro `ioctl` no
   sabe `TIOCGPGRP`. Bash se encoge de hombros: sin `fg` ni `bg`,
   como cuando corre dentro de una tubería. Sigue.
3. **Imprime su prompt.** `bash-5.2$`. Bash *arrancó*.
4. Y entonces readline espera el teclado con la syscall 72 —
   **`pselect6`** — recibe ENOSYS, lo interpreta como fin de archivo,
   y bash se despide con un `exit` educado.

Bash murió saludando. La distancia entre K OS y el shell más usado del
planeta era exactamente **una syscall y cuatro cortesías**.

## El pago

```rust
// kernel/src/abi.rs — lo que bash pregunta antes de dar el prompt
// get[e]uid / get[e]gid: en K OS no hay usuarios; todos somos root.
174 | 175 | 176 | 177 => 0,
// pselect6: readline espera el teclado con esto. Contestamos "hay
// 1 fd listo" sin tocar los sets: el read() siguiente bloquea en el
// tty cocinado, que es exactamente la semántica que ya teníamos.
72 => 1,
// getsockname / getpeername: bash pregunta si stdin es un socket
// de red — herencia de cuando los shells llegaban por rsh. No lo es.
204 | 205 => -88, // ENOTSOCK
```

Cada línea tiene su filosofía:

- **`getuid → 0`**: no es una mentira — en K OS *de verdad* no hay
  usuarios. Por eso el prompt cambió de `$` a `#`: bash cree que eres
  root, y tiene razón, porque aquí no hay otra cosa que ser.
- **`pselect6 → 1`**: esta sí es una mentira, y va confesada con el
  protocolo del capítulo 38: *un stub puede vivir donde sea mientras
  todos los caminos cuenten la misma mentira*. Decimos "hay un fd
  listo" sin mirar; el `read()` que viene después bloquea en el tty
  cocinado hasta que llegue la línea — la semántica neta es idéntica a
  la que siempre tuvimos. La factura: un `read -t 5` de bash no
  expirará jamás, porque el timeout vivía en el `pselect` que ahora
  contesta sin esperar. Ejercicio 41.4.
- **`getpeername → ENOTSOCK`**: la syscall 205 es arqueología viva.
  Bash pregunta si su stdin es un socket **para saber si naciste por
  la red** — la herencia de `rsh`, el abuelo de ssh. Contestarle "esto
  no es un socket" (-88) es más honesto que ENOSYS, porque es la
  respuesta que Linux daría.
- Y **`faccessat2`** (439, no está en el recorte): la usa el `execvp`
  de bash para preguntar si un archivo es ejecutable. Se enchufa al
  `faccessat` del capítulo 37 ignorando los flags nuevos.

```mermaid
sequenceDiagram
    participant R as readline
    participant K as kernel (puente)
    participant V as VFS
    participant T as tty (cocinado)
    R->>K: pselect6(stdin)
    K-->>R: 1 ("hay algo") — sin mirar
    R->>K: read(0, &c, 1)
    K->>V: READ consola
    V->>T: READ (aparca hasta la línea)
    Note over T: el humano teclea...<br/>eco local, backspace, Enter
    T-->>V: "ls\n"
    V-->>K: bytes
    K-->>R: 'l'
```

## El teatro del termios

Quedaba una vergüenza escondida. `tcgetattr` es `ioctl(TCGETS)`, y
nuestro `ioctl` de consola contestaba `0` a *cualquier* comando **sin
rellenar el struct**. Éxito sin contenido: readline leía la basura que
hubiera en el stack del llamante y decidía su comportamiento según ese
azar. Funcionaba — *por suerte*. En esta casa la suerte es un bug que
aún no ha confesado.

Ahora `TCGETS` devuelve siempre el mismo termios de tty cocinado de
toda la vida — `ICRNL`, `OPOST|ONLCR`, `CS8`, `ICANON|ECHO|ISIG`, el
Ctrl-C en `VINTR` — y los `TCSETS*` siguen contestando `0` sin cambiar
nada, porque el agente tty no sabe (aún) salir del modo cocinado.

Y el determinismo destapó la cicatriz que la basura tapaba: readline
"apaga" el eco con `tcsetattr` (que miente), redibuja la línea por su
cuenta, el tty la había echoado ya mientras tecleabas — y **cada línea
sale dos veces**. Antes no pasaba porque la basura del stack, según el
día, convencía a readline de que la terminal era tonta. Elegimos la
cicatriz visible y determinista sobre la elegancia por accidente: el
eco doble es el ejercicio 41.1 mirándote. Mientras tanto,
`/host/bash --norc --noediting` da una sesión limpia.

## Lo que funciona (que es: bash)

```text
bash-5.2# for i in 1 2 3; do echo vuelta $i; done
vuelta 1
vuelta 2
vuelta 3
bash-5.2# echo $((6*7))
42
bash-5.2# true && echo and-funciona || echo and-roto
and-funciona
bash-5.2# ls /host/cu | /host/cu/head -3
tee
md5sum
split
bash-5.2# x=mundo; echo "hola ${x^^}"
hola MUNDO
bash-5.2# echo dato | { read z; echo leido:$z; }
leido:dato
bash-5.2# echo echo hola-desde-guion > /disk/g.sh
bash-5.2# /disk/g.sh
hola-desde-guion
```

Fíjate en las dos últimas líneas, porque son un regalo: `/disk/g.sh`
no tiene shebang y el PEA no sabe ejecutar nada que no sea ELF. El
`execve` devuelve su error, bash lo recibe, **y lo relanza él mismo
como guion** — el fallback ENOEXEC que los shells llevan haciendo
desde los años 80. K OS no sabe ejecutar scripts; bash finge que sí
por nosotros.

Un bucle `for` corriendo sobre nuestro fork con copy-on-write, una
tubería bash→coreutils sobre los pipes del capítulo 13, una redirección
que atraviesa VFS→ext2→blk hasta un disco virtio, y la expansión
`${x^^}` que no toca el kernel para nada. Y el juez de siempre: el
examen `posix(1)` del capítulo 38, lanzado *desde dentro de bash*,
**56 de 56** entre `/host` y `/disk`.

## ¿Y zsh?

La pregunta pedía dos shells, y la honestidad obliga: zsh es otro
animal. Su editor de línea (zle) *vive* en modo raw — no es un adorno
que se quita con `--noediting`, es su corazón — así que exige el
termios de verdad que el agente tty aún no habla. Suma los process
groups reales, los módulos dinámicos (compilable estático, pero a
contracorriente), y la cuenta sale: zsh no cuesta una syscall y cuatro
cortesías; cuesta pagar primero los ejercicios 41.1 y 41.2. Es el
examen final de esta parte del libro, y queda para el lector.

## Pruébalo

```sh
./scripts/mkbash.sh     # compila y despliega en ~/.kos/hostshare
make run
K$ /host/bash --norc --noediting
bash-5.2# for i in uno dos tres; do echo $i; done
```

## Ejercicios

- **41.1** El eco doble: enséñale al agente tty un mensaje "modo raw"
  (sin eco, entrega byte a byte, `VMIN`/`VTIME`) y cablea `TCSETS`
  hasta él. Readline entero — flechas, Ctrl-A, historial — despierta
  solo cuando lo hagas.
- **41.2** Job control: `setpgid` de verdad en el PEA, `TIOCGPGRP` /
  `TIOCSPGRP` en el tty, `SIGTSTP`/`SIGCONT`, y el Ctrl-Z que falta
  desde el capítulo 14. Premio: `fg`, `bg` y bash sin su queja de
  arranque.
- **41.3** Shebang: enséñale al cargador del PEA a leer `#!` y
  relanzar el intérprete. Dos líneas de formato, un mundo de scripts.
- **41.4** Un `pselect6` menos mentiroso: para la consola, pregunta al
  tty si hay línea aparcada; con timeout, usa el timer del capítulo 3.
  `read -t 5` por fin expirará.
- **41.5** zsh. Todo lo anterior, junto. El que lo logre, que abra un
  issue con la foto.
