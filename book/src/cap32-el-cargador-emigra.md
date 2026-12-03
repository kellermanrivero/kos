# Capítulo 32 — El cargador emigra: exec como política

La última frontera del epílogo era "el VM server fuera del kernel".
Este capítulo paga su mitad honesta: de toda la política de memoria
que el kernel aún retenía, la más gorda era **el cargador** — parsear
ELF, decidir el layout, construir la imagen de cada exec. Hoy emigra
al PEA, que para eso es el agente de la política de procesos. (La otra
mitad — que las propias tablas de páginas vivan fuera, con pagers a la
MINIX — queda nombrada como la tesis que siempre fue.)

## 32.1 El reparto: cuatro mecanismos y un invariante

El kernel estrena la mesa de **dominios aparcados**: espacios de
direcciones en construcción, sin dueño todavía. Cuatro syscalls
privilegiadas — `as_new`, `as_map`, `as_write`, `as_free` — y un
detalle de diseño que vale el capítulo entero: la codificación de
permisos de `as_map` es `{RO, RW, RX}`. **W+X no tiene número.** La
política (ahora en espacio de usuario) puede equivocarse cuanto
quiera; el mecanismo no puede ni deletrear el error. Cuando muevas
política fuera del kernel, los invariantes no emigran con ella — se
quedan, convertidos en tipos.

## 32.2 El exec nuevo

```mermaid
sequenceDiagram
    participant P as proceso (execve)
    participant K as puente (kernel)
    participant PEA
    participant V as VFS/ramfs
    P->>K: execve(path, argv)
    K->>PEA: EXEC_REQ {path}
    PEA->>V: OPEN + READ_BIG (grants: el binario entero)
    PEA->>PEA: parsear ELF, unión de permisos por página
    PEA->>K: as_new / as_map / as_write (la imagen, pieza a pieza)
    PEA-->>K: EXEC_R {handle, entry, fin}
    K->>K: pila musl + sigpage + instalar el dominio aparcado
    K-->>P: eret: el programa nuevo despega
```

La lección de la unión de permisos por página (cap. 7) se muda con el
cargador: ahora es un bucle de usuario en el PEA. El kernel conserva
lo que es suyo: la pila inicial de musl (contrato del ABI), la sigpage
(página del kernel), el swap final — y el **génesis**: los agentes del
boot image los sigue cargando él, porque el PEA no puede cargarse a sí
mismo. Todo exec posterior al arranque es política de usuario.

Y la danza de cancelación del cap. 20 regala robustez sin pedirla: si
una señal interrumpe el execve a mitad, el drenaje del RPC_ABORT
recupera la respuesta del PEA si ya venía en vuelo — el dominio
aparcado nunca se huérfana.

## 32.3 La cicatriz: la carrera que confesó bajo tortura

Tras la mudanza, `dns` colgaba... a veces. `http` — que resuelve DNS
con el mismo código — pasaba. La imagen de dns resultó intachable (la
IP llegaba perfecta al agente net); el colgado vivía en la espera del
TX del driver de red... y al añadir prints de diagnóstico, **el bug
desapareció: 3 de 3 éxitos**. El clásico heisenbug de carrera: el
cargador nuevo cambió el timing del arranque y una ventana de wakeup
perdido en la frontera del dispositivo — teóricamente cerrada, cap. 17
— encontró su rendija en SMP.

Para una carrera que los prints espantan, la respuesta no es
encontrar la rendija exacta: es hacerla **inofensiva por diseño**. Los
despertadores del cap. 27 blindan ahora toda espera de hardware: antes
de cada `receive` contra el dispositivo, una alarma de 5 ms. Si la IRQ
se pierde en la carrera que sea, la espera eterna degenera en un
sondeo lento. Cinco corridas de estrés después: cinco de cinco. La
regla final de la colección: *a la frontera del hardware no se va sin
despertador* — y su corolario de ingeniería: contra un heisenbug, un
cinturón de seguridad vale más que una autopsia perfecta.

## 32.4 Pruébalo

```sh
K$ ls /bin | wc        ← cada uno de estos binarios lo cargó el PEA
K$ cow                 ← 1 MB de BSS: la unión de páginas, en usuario
K$ noexiste
sh: no existe: /bin/noexiste   ← el ENOENT ahora viaja PEA → puente
```

El kernel ya no contiene ni una línea que entienda ELF (el parser vive
en `kos-fmt`, compartido con el PEA — compilado dos veces, como el
cpio del cap. 8). Grep de despedida: `grep -r Elf kernel/src/` solo
encuentra el génesis del arranque. El resto es política — y la
política, en esta casa, es de los agentes.
