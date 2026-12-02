# Capítulo 9 — Emulando POSIX: fork, exec y el shell

Este es el capítulo hacia el que marchaba todo el libro. Al final hay un
prompt — `K$ ` — y detrás de cada comando que tecleas, el rito completo de
UNIX: **fork, exec, wait**. La gracia de K OS es *dónde* vive cada pieza
del rito: el kernel hace la mecánica, y la política — qué es un padre, un
zombie, un huérfano — vive en un agente como cualquier otro: el **PEA**.

## 9.1 El reparto: mecánica abajo, política arriba

Piensa en lo que fork() realmente es, y verás dos trabajos distintos:

1. **Duplicar un dominio** — copiar tablas de páginas y memoria, clonar un
   TrapFrame con `x0 = 0`. Solo el kernel puede: es MMU puro.
2. **Saber qué significa** — que el nuevo es *hijo* del viejo, que cuando
   muera dejará un código de salida que *alguien* tiene derecho a recoger,
   que los huérfanos los adopta init. Eso no toca ni un registro de
   hardware: es contabilidad. Política.

K OS corta por esa línea exacta:

```mermaid
sequenceDiagram
    participant S as sh (padre)
    participant K as kernel (puente)
    participant P as PEA (agente 1)
    S->>K: svc clone(SIGCHLD)
    K->>K: fork_current: dominio copiado,<br/>TrapFrame clonado, x0=0 en el hijo
    K->>P: PROC_BORN {hijo=9}  (firmado: from=sh)
    K-->>S: x0 = 9
    Note over S: waitpid(9, ...)
    S->>K: svc wait4
    K->>P: PROC_WAIT — y sh queda dormido
    Note over P: el hijo 9 hace exit(0)...
    P->>K: PROC_WAIT_R {pid=9, status}
    K-->>S: x0 = 9, *wstatus = 0
```

El PEA ([`agents/pea/src/main.rs`](https://github.com/kellermanrivero/virtuos))
es puro estado y mensajes: `parent[]`, `zombie[]`, `waiting[]` y cuatro
reglas. Si un hijo muere y su padre ya esperaba, entrega inmediata; si no,
a la sala de zombies hasta el próximo `wait`. Si muere alguien con hijos,
sus hijos quedan huérfanos. Léelo entero: es la semántica de procesos de
UNIX en 120 líneas, sin una sola línea de gestión de memoria mezclada.

(El pid, por cierto, *es* el AgentId. Ninguna tabla de traducción: el
disfraz POSIX reutiliza la identidad del actor.)

## 9.2 fork: la copia ansiosa

`fork_current` ([`kernel/src/task.rs`](https://github.com/kellermanrivero/virtuos))
usa el nuevo `AddrSpace::duplicate()`: recorrer las tablas del padre hoja a
hoja y copiar **cada página mapeada** a un marco nuevo, mismos permisos,
misma dirección virtual. Sin copy-on-write: un fork de sh copia sus ~100 KB
enteros. El libro lo confiesa sin sonrojo — COW es una *optimización*
(buena, clásica, y perfecta para que la añadas tú: los ingredientes — bits
de permisos, page faults del capítulo 3 — ya están todos).

El detalle bonito: el TrapFrame del hijo es el del padre byte a byte salvo
`x[0] = 0`. Padre e hijo "retornan" de la misma syscall, en la misma
dirección, con las mismas pilas — y una sola celda de 8 bytes les cuenta
quién es quién. `if (fork() == 0)` funciona por esos 8 bytes.

## 9.3 exec: la metamorfosis

`execve` es filosóficamente lo contrario: misma identidad, cuerpo nuevo.
El puente ([`kernel/src/abi.rs`](https://github.com/kellermanrivero/virtuos)):

1. Lee la ruta y el `argv` del dominio viejo — **antes** de destruir nada.
2. Trae el binario **por el camino honesto**: mensajes al VFS, 32 bytes
   por viaje. Un sh de 100 KB son ~3300 mensajes, unas décimas de segundo.
   (¿Tentado de que el kernel lea el initramfs directamente? Esa puerta
   trasera costaría la arquitectura entera; la lentitud se arregla en el
   capítulo 10.)
3. Reusa el cargador del capítulo 7 (`build_image`) y el constructor de
   pila del 7 (`ustack::build`) con los argv nuevos.
4. Cambia el dominio del agente **en caliente**: el viejo AddrSpace se
   libera, TTBR0 se recarga, y — la línea que cuesta una tarde de
   depuración si falta — `tlbi`: el TLB aún recuerda traducciones del
   cuerpo anterior, y ejecutarías el programa viejo en páginas liberadas.
5. Reescribe el TrapFrame: PC en el entry nuevo, registros a cero. El
   `eret` de siempre hace el resto.

## 9.4 El shell, por fin

[`userland/sh.c`](https://github.com/kellermanrivero/virtuos) es el
esqueleto clásico, legible en una sentada: `fgets` → trocear → ¿builtin? →
si no, `fork + execve + waitpid`, con búsqueda en `/bin`. E
[`init`](https://github.com/kellermanrivero/virtuos) es el pid 1 de
manual: muestra el motd, lanza el shell, **adopta y recoge huérfanos** en
su bucle de `wait`, y si el shell muere, lo relanza — nuestro primer
supervisor, humilde anticipo del capítulo 11.

Las confesiones de alcance, para que el lector no las descubra a traición:
sin `cd` (no hay cwd en el VFS — buen ejercicio), sin pipes ni
redirecciones (necesitan herencia de descriptores entre agentes), sin
señales (`rt_sigprocmask` se asiente con un stub: musl lo invoca en cada
fork y nadie espera recibir señales todavía), y los descriptores >2 no se
heredan en fork (el shell solo usa 0/1/2, que el VFS da a cualquiera).

## 9.5 Pruébalo

```sh
$ make run
```

```text
init: userland de K OS arriba
Bienvenido a K OS: un microkernel de agentes.

K OS sh — escribe 'help' si andas perdido
K$ ls /bin
cat  echo  fcat  hello  init  ls  sh
K$ echo hola mundo
hola mundo
K$ cat /etc/motd
Bienvenido a K OS: un microkernel de agentes.
K$ exit 7
init: el shell salio (status 7); relanzando

K OS sh — escribe 'help' si andas perdido
K$
```

Detente un segundo en lo que acaba de pasar. Cada comando: el tty coció la
línea (cap. 8), el shell la leyó por mensajes (cap. 8), fork duplicó un
dominio (cap. 4), el PEA anotó la genealogía (cap. 6), exec trajo un ELF a
mensajes y lo cargó (cap. 7), el programa habló con la consola vía dos
agentes (cap. 7), murió, el PEA entregó el cadáver a `waitpid`, y el
prompt volvió. **Y el `exit 7` viaja intacto**: shell → kernel → PEA →
init, que lo imprime y resucita al shell.

Un sistema operativo con forma de sociedad. Lo que falta ahora es mundo
exterior: un disco de verdad. VirtIO — la razón de ser de la máquina
`virt` — nos espera en el próximo capítulo.
