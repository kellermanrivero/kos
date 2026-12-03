# Capítulo 13 — Tuberías: el alma de UNIX

Si el capítulo 12 pagó la deuda más clásica de la memoria, esta es la
más clásica de TODAS: el `|`. La idea que hizo grande a UNIX no fue
ningún subsistema — fue poder escribir `ls /bin | wc` y que dos
programas que no se conocen colaboren a través de un tubo de bytes.
Para llegar ahí hay que pagar tres peajes: una tabla de descriptores
**por proceso**, la **herencia** de esa tabla en fork, y el tubo mismo.

## 13.1 Dos pisos: el fd no es el archivo

Hasta ahora el VFS tenía una sola tabla plana ("fd global = slot + 3") y
los fd 0, 1 y 2 estaban cableados a la consola. Eso muere hoy, porque
`dup2(tubo, 1)` exige que **el fd 1 de ESTE proceso** apunte a otro
sitio sin despeinar al resto del mundo. El modelo real de UNIX tiene dos
pisos ([`agents/vfs/src/main.rs`](https://github.com/kellermanrivero/virtuos)):

```mermaid
flowchart LR
    subgraph P1["proceso sh (fds)"]
        A0["0 → consola"] ~~~ A1["1 → consola"]
    end
    subgraph P2["proceso ls (fds)"]
        B0["0 → consola"] ~~~ B1["1 → ⬤"]
    end
    subgraph P3["proceso wc (fds)"]
        C0["0 → ⬤"] ~~~ C1["1 → consola"]
    end
    subgraph OF["tabla GLOBAL de archivos abiertos"]
        W["tubo: extremo W<br/>refs=1"]
        R["tubo: extremo R<br/>refs=1"]
        PIPE[("ring buffer<br/>1 KB")]
    end
    B1 --> W --> PIPE
    C0 --> R --> PIPE
```

- **Piso de arriba** (por proceso): un array pequeño de fds. Cada
  entrada apunta a un archivo abierto global, o al centinela "consola"
  (la herencia implícita de 0/1/2 que siempre tuvimos).
- **Piso de abajo** (global): el *archivo abierto* — nodo + offset +
  **contador de referencias**.

La separación compra exactamente las dos semánticas que POSIX manda y
que nadie recuerda hasta que le muerden: tras un `fork`, padre e hijo
**comparten el offset** (sus fd apuntan al MISMO archivo abierto); y
`dup2` no copia nada — apunta dos fd al mismo sitio.

## 13.2 La herencia: dos avisos del puente

¿Cómo se entera el VFS de que hubo un fork? El puente, que es quien
fabrica al hijo, le manda un aviso (`FD_FORK`): "el hijo N hereda la
tabla del remitente". El VFS copia el array de fds e incrementa el
contador de cada archivo abierto apuntado. Y el aviso simétrico
(`FD_EXIT`) llega cuando un proceso muere — por `exit()` o abatido por
un fault — y cierra todo lo que el difunto dejó abierto.

El orden, que parecería el problema difícil, sale gratis: el buzón del
VFS es FIFO. El `FD_FORK` se encola ANTES que cualquier syscall
posterior del hijo, así que el VFS nunca ve a un proceso usar fds que
"aún no ha heredado".

## 13.3 El tubo: un ring buffer y el arte de aparcar

Una tubería es el objeto más simple del sistema: 1 KB de ring buffer y
dos contadores (archivos abiertos apuntando al extremo R y al W). Lo
interesante no es el buffer — es **quién espera y cómo**. El VFS es un
solo bucle `receive → responder` y tiene PROHIBIDO bloquearse; pero un
`read()` de un tubo vacío debe esperar, quizá minutos.

La respuesta es la misma del tty en el capítulo 8: **aparcar**. Si no
puede atender la petición ya, el VFS la anota en una colita (quién era,
cuánto quería) y simplemente... no responde. El agente que preguntó se
queda dormido en su `receive` — bloquearlo es gratis, para eso están
los mailboxes. Cuando el estado cambia, una sola función (`pump`) drena
todo el progreso posible:

```mermaid
flowchart TB
    E["cambio de estado:<br/>write / read / close de un extremo"] --> PUMP{{"pump()"}}
    PUMP -->|"hay datos y lector aparcado"| D1["entregar bytes al lector"]
    PUMP -->|"hay hueco y escritor aparcado"| D2["absorber su trozo, responderle"]
    PUMP -->|"writers == 0 y vacío"| D3["EOF (len 0) a lectores aparcados"]
    PUMP -->|"readers == 0"| D4["EPIPE a escritores aparcados"]
    D1 --> PUMP
    D2 --> PUMP
```

El **EOF** es la regla de oro de las tuberías, y es puro conteo de
referencias: `read()` devuelve 0 solo cuando TODOS los fd del extremo
de escritura se han cerrado. Por eso el shell cierra sus copias del
tubo inmediatamente después de repartirlas — si no, `wc` esperaría un
EOF que nunca llega, porque el propio sh aún podría escribir. Ese bug
(olvidar un close en el padre) es el rito de iniciación de todo el que
ha programado un shell; que no te lo cuenten.

## 13.4 El fontanero: sh con `|`

```c
pid = fork();
if (pid == 0) {
    if (prevfd >= 0) { dup2(prevfd, 0); close(prevfd); }   /* stdin ← tubo anterior */
    if (fds[1] >= 0) { dup2(fds[1], 1); close(fds[1]); close(fds[0]); } /* stdout → tubo */
    execve(path[s], stage[s], envp);
}
```

La elegancia del diseño UNIX está en lo que `ls` y `wc` NO saben: nada.
`ls` escribe en su fd 1 como siempre; `wc` lee de su fd 0 como siempre.
Toda la fontanería ocurrió entre el fork y el exec, en ese instante en
que el hijo todavía es código del shell pero ya tiene su propia tabla
de descriptores. La secuencia completa de `ls /bin | wc`:

```mermaid
sequenceDiagram
    participant SH as sh
    participant K as kernel (puente)
    participant V as VFS
    participant LS as ls
    participant WC as wc
    SH->>V: PIPE → fds 3 (R) y 4 (W)
    SH->>K: fork ×2 (FD_FORK: heredan 3 y 4)
    Note over SH: close(3), close(4) — ¡crucial!
    LS->>LS: dup2(4,1); exec ls
    WC->>WC: dup2(3,0); exec wc
    LS->>V: WRITE fd1 → al ring del tubo
    WC->>V: READ fd0 → bytes del ring (o aparcado)
    LS->>K: exit → FD_EXIT → writers=0
    V->>WC: EOF (len 0)
    WC->>V: WRITE fd1 (consola): "10 10 45"
```

## 13.5 El sepulturero: reap y la tabla que se agotaba

Las tuberías duplican los forks por comando, y eso destapó una deuda
silenciosa del capítulo 5: los agentes muertos **nunca soltaban su
slot** (ni su pila de kernel). El comentario en `exit_current` lo
confesaba — "la kstack la reusamos cuando haya un recolector" — y el
recolector es este capítulo: una syscall nativa privilegiada (`reap`)
que libera el slot de un agente MUERTO, invocada por el PEA en el
momento exacto en que un `wait` recoge al difunto. La genealogía POSIX
ya sabía quién había sido recogido; solo faltaba avisar al kernel.

De paso, dos arreglos de la misma familia: los procesos **abatidos por
un fault** ahora también notifican su muerte (antes, un hijo estrellado
dejaba a su padre esperando para siempre en wait4), y los huérfanos son
adoptados de verdad por init — cuyo bucle de `wait` los recoge y
entierra. El sistema ya aguanta una sesión infinita de comandos; antes,
la tabla de 64 agentes se agotaba en una tarde.

## 13.6 Pruébalo

```sh
$ make run
K$ ls /bin | cat
K$ ls /bin | wc
     10      10      45
K$ echo hola mundo | wc
      1       2      11
K$ cat /etc/motd | cat | cat | wc
      1       8      46
```

El tercero es el bonito: cuatro procesos, tres tuberías, y cada byte
del motd cruzó tres ring buffers del VFS — initramfs → ramfs → VFS →
cat → cat → cat → wc — sin que ningún programa supiera que vivía dentro
de una cadena. Composición: la palabra que UNIX le enseñó al mundo.
