# Capítulo 11 — El runtime de agentes: el silo

El libro empezó prometiendo que la abstracción fundamental no sería el
proceso sino el agente. Once capítulos después, los agentes del kernel
hacen de drivers y servidores — pero siguen siendo criaturas *caras*:
dominio propio, pila de kernel, decenas de KB. Erlang corre **millones**
de actores; Orleans, granjas enteras de grains. ¿Cómo? Multiplexando
actores ligeros sobre pocas unidades pesadas. Este capítulo construye esa
última pieza: el **silo**.

## 11.1 Dos pesos, una idea

```mermaid
flowchart TB
    subgraph K["agentes de KERNEL (caros, aislados por MMU)"]
        VFS["vfs"] --- TTY["tty"] --- SILO["<b>silo</b>"]
    end
    subgraph S["dentro del silo (baratos, aislados por software)"]
        A1(("echo-a")) --- A2(("count-a")) --- A3(("boom-x")) --- A4(("..."))
    end
    SILO === S
```

El silo es UN agente de kernel que aloja **muchos actores ligeros**: cada
uno, apenas un nombre, un estado y dos contadores. El aislamiento entre
ellos ya no lo da el MMU sino el software del silo — exactamente el trato
que ofrecen la máquina virtual de Erlang o el runtime de Orleans. Es la
misma relación que hay entre procesos e hilos verdes, elevada a filosofía.

## 11.2 Activación virtual: los actores no se crean, se nombran

La idea más elegante de Orleans: un actor **existe siempre,
conceptualmente**. Nadie hace `new`: invocas a `count-a` y, si no estaba
materializado, el runtime lo activa en ese instante
([`agents/silo/src/main.rs`](https://github.com/kellermanrivero/virtuos),
`activate()`). El nombre decide el comportamiento — `echo-*`, `count-*`,
`boom-*` — y la identidad es el nombre completo: `count-a` y `count-b`
son actores distintos con estados distintos.

```text
K$ actors call count-a 5
count-a -> 5                  ← primera invocación: activado + estado 5
K$ actors call count-a 3
count-a -> 8                  ← el ESTADO sobrevive entre invocaciones
```

## 11.3 Supervisión: deja que se estrelle

`boom-*` es un actor con un bug de fábrica: explota cada tercera
invocación. En un sistema clásico, un bug así burbujea hacia arriba hasta
tirar algo importante. La doctrina Erlang es la contraria — *let it
crash*: no programes defensivamente; deja que el actor muera y que un
**supervisor** lo reencarne con estado limpio:

```text
K$ actors call boom-x 1
boom-x -> 1
K$ actors call boom-x 1
boom-x -> 2
K$ actors call boom-x 1
[silo] actor estrellado; reiniciado
boom-x se estrello y fue REINICIADO por el supervisor
K$ actors list
actor            msgs  reinicios
count-a             1          0
boom-x              3          1
```

Nuestra estrategia es la *one-for-one* de los supervisores de Erlang:
cae uno, renace ese uno. Y la genealogía completa del sistema ya forma un
árbol de supervisión de tres pisos, construido sin darnos cuenta:

```mermaid
flowchart TB
    KERN["kernel<br/><i>mata agentes que hacen fault (cap. 5)</i>"]
    INIT["init<br/><i>resucita al shell (cap. 9)</i>"]
    SILO2["silo<br/><i>reinicia actores ligeros</i>"]
    KERN --> INIT --> SH["sh"]
    KERN --> SILO2 --> B(("boom-x"))
    SILO2 --> C(("count-a"))
```

## 11.4 El truco final: un proceso POSIX que habla actor

¿Cómo habla el comando `actors` (un binario musl corriente) con el silo?
Sin archivo de dispositivo, sin ioctl: **con las syscalls nativas de
K OS**. La función `syscall(2)` de musl pasa cualquier número por `x8`, y
nuestro despacho reserva `0x1000+` para el vocabulario nativo — así que
[`userland/actors.c`](https://github.com/kellermanrivero/virtuos) hace
`syscall(0x1001, SILO, &msg)` y está enviando mensajes como el agente que
siempre fue.

Ese es el cierre conceptual del libro: la "emulación POSIX" nunca fue una
jaula. Un proceso ES un agente con disfraz, y puede quitárselo cuando le
convenga. Los dos mundos — el UNIX de 1970 y los actores de 1973 —
conviven en el mismo binario.

## 11.5 Lo que el silo no hace (todavía)

El silo de verdad — el que este capítulo te deja a tiro — añadiría:
mailboxes *por actor* (aquí la cola del silo se procesa en orden),
`link`/`monitor` entre actores (que la muerte de uno notifique a otros),
estrategias de supervisión declarables (one-for-all, rest-for-one,
límites de reinicio), desactivación de actores ociosos y — el sueño
Orleans — *persistencia*: que `count-a` recuerde su estado tras un
reinicio del sistema, guardándolo vía VFS. Ninguna de esas piezas
requiere tocar el kernel: todo es espacio de usuario. Esa es la tesis del
libro, demostrada una última vez.

## 11.6 Pruébalo

```sh
$ make run
K$ actors call echo-hola 42
K$ actors call count-a 5
K$ actors call count-a 3
K$ actors call boom-x 1      # (tres veces)
K$ actors list
```

Con esto, el plan original está completo. Lo que sigue es otra cosa:
mirar atrás (el epílogo y su lista honesta de deudas) — y empezar a
pagarlas, un capítulo por deuda. La primera, el clásico entre los
clásicos: el capítulo 12.
