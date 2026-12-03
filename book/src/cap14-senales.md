# Capítulo 14 — Señales: el Ctrl-C por fin mata

Los stubs del capítulo 9 llevaban cinco capítulos prometiendo esto: que
`rt_sigaction` dejara de asentir con la cabeza y que un Ctrl-C hiciera
lo que todo el mundo espera — matar al comando, respetar al shell. Las
señales son el mecanismo más viejo y más raro de UNIX: una llamada a
función **que nadie hizo**, inyectada por el kernel en mitad de lo que
sea que el proceso estuviera haciendo.

## 14.1 El reparto de siempre

Fiel al microkernel, la maquinaria se parte en tres jurisdicciones:

- **El kernel** pone el mecanismo puro: un bitmap de señales pendientes
  por agente, la tabla de handlers, el empujón del contexto y el
  `sigreturn`. No sabe qué es un "primer plano".
- **El tty** solo sabe de teclas: ve el byte `0x03`, descarta la línea a
  medias, escribe `^C` y le pasa la patata caliente al PEA (`TTY_INT`).
- **El PEA**, el genealogista, decide QUIÉN muere. Es el único que puede:
  la pregunta "¿quién está en primer plano?" es pura genealogía.

```mermaid
sequenceDiagram
    participant U as teclado
    participant T as tty
    participant P as PEA
    participant K as kernel
    participant C as cat (la víctima)
    U->>T: 0x03
    T->>T: "^C", descartar línea
    T->>P: TTY_INT
    P->>P: ¿primer plano? → cat
    P->>K: sig_post(cat, SIGINT)
    K->>C: pendiente=SIGINT → acción por defecto: morir
    K->>P: PROC_EXIT (póstumo) → despierta el wait4 de sh
```

## 14.2 Grupos de proceso de los pobres

POSIX resuelve el "¿a quién va el Ctrl-C?" con grupos de proceso y
`tcsetpgrp`. Nuestro sh no sabe nada de eso, así que el PEA usa una
heurística genealógica que cabe en cuatro líneas: es primer plano todo
hijo de un *waiter* cuyo propio padre también espera — y que no esté él
mismo esperando a nadie.

Desenrollada: init espera a sh (siempre), sh espera al comando (solo
mientras corre uno). El comando es hijo de un waiter (sh) cuyo padre
(init) también espera: **víctima**. sh está esperando a alguien:
**perdonado**. ¿Ctrl-C en el prompt? sh no espera a nadie, no hay
waiters encadenados: **nadie muere**. Una tubería entera (`cat | wc`):
los dos son hijos de sh: **mueren los dos**. Grupos de proceso de los
pobres — pero el libro confiesa el nombre verdadero del ejercicio.

## 14.3 La entrega: congelar, desviar, descongelar

Si hay handler registrado, al volver el agente a EL0 (de una syscall o
de una interrupción del timer — por eso funciona en pleno cálculo), el
kernel congela el contexto COMPLETO en la pila del usuario: el TrapFrame
y los 32 registros vectoriales — el handler va a ejecutar `printf`, y el
`memcpy` de musl pisa registros `q` sin pedir permiso. Luego desvía:

```text
sp_el0 ← sp - 800 (el blob)      x0 ← número de señal
elr    ← handler                 x30 ← ¿y la vuelta?
```

Ese `x30` esconde la pieza más curiosa del capítulo. En AArch64 el
retorno de un handler no es un `ret` cualquiera: hay que avisar al
kernel (`rt_sigreturn`) para que restaure el contexto congelado. Linux
inyecta ese trampolín en el **vdso**; nosotros no tenemos vdso, así que
K OS fabrica una **sigpage**: una página global de solo-lectura con 8
bytes útiles — `mov x8, #139; svc #0` — mapeada en todos los procesos
en la misma dirección. Nuestro vdso de bolsillo. (Y `duplicate()`
aprende a heredarla sin contabilizarla: es del kernel, no del proceso.)

```mermaid
flowchart LR
    A["cálculo<br/>(instrucción N)"] -->|"señal pendiente<br/>al salir del trap"| B["handler(2)<br/>pila: contexto congelado"]
    B -->|"return → x30"| C["sigpage:<br/>mov x8,#139; svc"]
    C -->|"rt_sigreturn:<br/>restaurar blob"| A2["cálculo<br/>(instrucción N, otra vez)"]
```

El `sigreturn` tiene una elegancia escondida: restaura el TrapFrame
entero... y devuelve `frame.x[0]` — que el despacho de syscalls
escribirá de vuelta en `x0`. Restaurarlo y "devolverlo" son la misma
cosa: el clobber se anula a sí mismo.

## 14.4 Sin handler: la muerte, y la muerte YA

La acción por defecto de casi todas las señales es terminar. Y aquí la
decisión de diseño importante del capítulo: **no hay EINTR**. En UNIX,
una señal interrumpe la syscall bloqueante y el proceso revive con
`-EINTR`; eso exige despertar a un agente dormido en mitad de un
`receive` del kernel y desenredar la pila de RPCs del puente. Nuestro
atajo honesto: si la acción es morir, el kernel mata al agente *desde
fuera*, duerma donde duerma (`kill_agent`): lo marca muerto, libera su
dominio y envía él mismo los avisos póstumos — PROC_EXIT al PEA,
FD_EXIT al VFS — **firmados como el difunto**, porque el difunto ya no
puede hablar. El `cat` bloqueado leyendo el teclado muere al instante.
(Con handler y bloqueado, la señal espera a que la syscall termine: esa
es la limitación que queda, confesada.)

## 14.5 La cicatriz: el fantasma del lector muerto

El primer Ctrl-C funcionó a la primera... y la siguiente línea tecleada
desapareció. El `cat` recién ejecutado había dejado un READ aparcado en
el tty; al morir, nadie lo retiró. La siguiente línea fue a parar al
difunto — enviada a un agente muerto, perdida para siempre — y el shell
recibió la línea de DESPUÉS. Un fantasma comiéndose el teclado.

La moraleja es gemela de la del TLS (cap. 12): *aparcar una petición
crea estado en nombre de otro, y ese estado hay que limpiarlo cuando el
otro muere*. El FD_EXIT del VFS ahora purga las colas de las tuberías y
avisa al tty (`TTY_CANCEL`) de que olvide los READ del muerto.

## 14.6 Pruébalo

```sh
$ make run
K$ cat            ← bloqueado leyendo; pulsa Ctrl-C
^C
sh: salio con 130  ← 128 + SIGINT(2): la convención de siempre
K$ sigdemo
sigdemo: calculando; Ctrl-C para interrumpir (2 veces = salir)
...........^C
[sigdemo] SIGINT atrapado en pleno calculo!
.......^C
[sigdemo] SIGINT atrapado en pleno calculo!
sigdemo: dos senales bastan; salgo civilizadamente
```

Los puntos siguen apareciendo después del primer `^C`: el handler corrió
y el cálculo retomó **la misma instrucción** donde lo congelaron. Prueba
también `cat | wc` + Ctrl-C (muere la tubería entera) y un Ctrl-C en el
prompt (no muere nadie). El shell, imperturbable.
