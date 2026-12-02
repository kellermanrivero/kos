# Capítulo 0 — ¿Por qué un microkernel de agentes?

Antes de escribir una línea de código hay que tomar la decisión más cara de
todas: **¿qué forma tiene el sistema?** Este capítulo justifica las dos
apuestas de K OS — microkernel y agentes — y dibuja el mapa completo que el
resto del libro irá rellenando.

## 0.1 Monolítico contra microkernel

Un kernel **monolítico** (Linux, los BSD) mete todo en el modo privilegiado:
planificador, sistemas de archivos, drivers, pila de red. Todo comparte un
espacio de direcciones; una llamada de un subsistema a otro es una llamada de
función. Es rápido y es cómodo — y un puntero corrupto en el driver de la
webcam puede escribir encima de la tabla de procesos.

Un **microkernel** (MINIX 3, seL4, QNX) invierte la apuesta: en modo
privilegiado queda solo lo que *no puede* vivir en otro sitio — cambiar de
contexto, repartir mensajes, manipular el MMU, atender interrupciones — y todo
lo demás se convierte en programas de usuario sin privilegios que se hablan
por mensajes. El sistema de archivos es un programa. El driver de disco es un
programa. Si el driver de disco se corrompe, *se reinicia*, como se reinicia
un navegador web.

```mermaid
flowchart LR
    subgraph M["Kernel monolítico"]
        direction TB
        app1[aplicación] -->|syscall| big["KERNEL<br/>planificador + VFS + FS<br/>+ drivers + red + ..."]
        big --> hw1[(hardware)]
    end
    subgraph U["Microkernel"]
        direction TB
        app2[aplicación] -->|mensaje| vfs[servidor VFS]
        vfs -->|mensaje| fs[servidor FS]
        fs -->|mensaje| drv[driver de disco]
        micro["microkernel: mensajes,<br/>planificador, MMU, IRQs"]
        drv -->|"MMIO (mapeado)"| hw2[(hardware)]
        app2 -.-> micro
        vfs -.-> micro
        fs -.-> micro
        drv -.-> micro
    end
```

El precio es el rendimiento de cruzar fronteras: donde el monolítico hace una
llamada de función, el microkernel hace dos cambios de contexto. La famosa
[discusión Tanenbaum–Torvalds de 1992](https://es.wikipedia.org/wiki/Debate_Tanenbaum-Torvalds)
giró exactamente sobre este punto, y ambos tenían razón: Linux ganó el mundo
porque en 1992 los cambios de contexto eran carísimos; los microkernels ganaron
los nichos donde el aislamiento vale más que los nanosegundos (QNX en tu
coche, seL4 en sistemas certificados, y todo hipervisor es en el fondo un
microkernel que ejecuta sistemas operativos como "procesos").

Para un sistema **educativo**, el microkernel gana sin discusión: cada
subsistema es un programa pequeño, con una interfaz explícita de mensajes que
se puede leer, dibujar y probar por separado. Este libro es la demostración.

## 0.2 Actores: la idea de Erlang y de Orleans

La segunda apuesta necesita más justificación, porque rompe con cuarenta años
de tradición UNIX.

El **modelo de actores** (Carl Hewitt, 1973) propone que la unidad de
computación sea el *actor*: una entidad con

- una **identidad** estable,
- un **estado privado** que nadie más puede tocar,
- un **buzón** (*mailbox*) donde recibe mensajes, y
- un comportamiento: al procesar un mensaje puede cambiar su estado, enviar
  mensajes a otros actores y crear actores nuevos.

No hay memoria compartida. No hay locks. Toda interacción es un mensaje
asíncrono. **Erlang** llevó esta idea a producción (centralitas telefónicas
con nueve nueves de disponibilidad) y añadió su ingrediente maestro: la
**supervisión**. Los actores se enlazan en árboles donde los padres vigilan a
los hijos; si un hijo muere, el supervisor lo reinicia según una estrategia
declarada. El lema es célebre: *let it crash* — no programes defensivamente,
deja que el actor falle y que la estructura lo recomponga.

**Microsoft Orleans** añadió el giro de los *actores virtuales* (grains): un
actor existe *siempre*, conceptualmente; el runtime lo **activa** bajo demanda
cuando alguien le escribe y lo desactiva cuando ocioso. El programador nunca
hace `new` ni `supervise`: pide "el grain del usuario 42" y el runtime se
ocupa de que exista.

```mermaid
flowchart TB
    subgraph erlang["Supervisión (Erlang)"]
        sup((supervisor)) --> w1((actor))
        sup --> w2((actor))
        sup --> sub((supervisor))
        sub --> w3((actor))
        w2 -. "crash ✗" .-> sup
        sup -. "restart ↻" .-> w2
    end
    subgraph orleans["Activación virtual (Orleans)"]
        caller[mensaje a 'usuario-42'] --> rt{¿activo?}
        rt -- sí --> g42((grain 42))
        rt -- no --> act["activar: cargar estado,<br/>crear instancia"] --> g42
    end
```

¿Y qué tiene esto que ver con sistemas operativos? **Todo.** Mira otra vez el
dibujo del microkernel: programas aislados que solo se comunican por mensajes,
con identidades conocidas, supervisados (MINIX 3 tiene un *reincarnation
server* que revive drivers muertos)... Un microkernel bien hecho *ya es* un
sistema de actores — solo que no se atreve a decirlo. K OS lo dice.

## 0.3 La arquitectura de K OS

En K OS, la abstracción que el kernel ofrece no es el proceso: es el
**agente**.

> **Agente (en el kernel):** un espacio de direcciones (*dominio*), un
> contexto de ejecución y un **mailbox**. Identificado por un `AgentId`
> estable. Lo único que un agente puede hacer hacia el exterior es enviar y
> recibir mensajes — y eso incluye hablar con el hardware, porque las
> interrupciones también llegan como mensajes.

Sobre esa única abstracción se construye todo el sistema:

```mermaid
flowchart TB
    subgraph el0["EL0 — espacio de usuario"]
        PEA["PEA<br/><i>POSIX Emulation Agent</i><br/>fork · exec · wait · pids"]
        VFS["VFS<br/>archivos abiertos,<br/>montajes, rutas"]
        RAMFS["ramfs / ext2<br/>sistemas de archivos"]
        TTY["tty<br/>driver PL011"]
        BLK["blk<br/>driver virtio-blk"]
        SILO["silo<br/>runtime de agentes ligeros<br/>+ supervisión"]
        SH["init, sh, ls, cat...<br/><i>binarios musl sin modificar</i>"]
    end
    subgraph el1["EL1 — microkernel"]
        K["agentes y dominios · mailboxes · planificador<br/>IRQ→mensaje · vircopy · puente POSIX"]
    end
    HW[("hardware: UART, GIC,<br/>timer, virtio-mmio")]
    PEA <--> K
    VFS <--> K
    RAMFS <--> K
    TTY <--> K
    BLK <--> K
    SILO <--> K
    SH <--> K
    K <--> HW
```

Las piezas, que iremos construyendo capítulo a capítulo:

| Pieza | Qué es | Capítulo |
|---|---|---|
| **Mailboxes** | colas acotadas de mensajes de 64 bytes en el kernel; `send` asíncrono con *backpressure*, `receive` bloqueante, IDs de correlación | 6 |
| **Agentes del sistema** | VFS, sistemas de archivos y drivers como agentes en EL0; el hardware les llega por MMIO mapeado y mensajes de IRQ | 7–8, 10 |
| **PEA** | el *POSIX Emulation Agent*: implementa fork/exec/wait y la tabla de pids... como un agente más | 9 |
| **Puente POSIX** | los binarios musl hacen syscalls de Linux; el kernel las traduce a mensajes hacia los agentes del sistema | 7–9 |
| **Silo** | un runtime en espacio de usuario que aloja miles de agentes *ligeros* con supervisión a la Erlang y activación a la Orleans | 11 |

## 0.4 POSIX como emulación, no como fundamento

La decisión más deliciosa del diseño: **un proceso UNIX es un disfraz que un
agente se pone**. Cuando un binario de musl ejecuta `read(fd, buf, n)`, lo que
ocurre es:

1. musl ejecuta `svc #0` con el número de syscall de Linux (63).
2. El kernel no tiene idea de archivos. Su **puente POSIX** convierte la
   syscall en un mensaje al agente VFS y bloquea al llamador esperando la
   respuesta correlacionada.
3. El VFS conversa por mensajes con el agente del sistema de archivos y/o el
   driver, usa `vircopy` (copia entre dominios mediada por el kernel) para
   dejar los datos en el buffer del llamador, y responde.
4. El puente despierta al agente llamador con el valor de retorno en `x0`.

El binario cree que habló con Linux. En realidad despertó a una pequeña
sociedad de actores. La gracia pedagógica es doble: vemos POSIX *desde fuera*
(¿qué contrato es realmente?) y ejecutamos software de verdad — musl estática
compila `sh`, `ls`, `cat` sin tocar una línea.

## 0.5 Lo que deliberadamente dejamos fuera

Un libro honesto declara sus simplificaciones el primer día. K OS, versión
libro: un solo core; `fork` copia con avaricia (sin *copy-on-write*); la
gestión de memoria vive en el kernel (MINIX 3 la tiene como servidor aparte);
sin señales POSIX, sin pipes, sin red (hasta el epílogo); GICv2 y páginas de
4 KB. Cada recorte se discute en su capítulo, con la puerta señalada para
quien quiera atravesarla.

En el próximo capítulo encendemos la máquina.
