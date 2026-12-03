# Capítulo 19 — SMP: cuatro cores y un candado gigante

La última deuda del epílogo era la más intimidante: despertar los otros
cores. Todo el kernel descansaba sobre una frase repetida desde el
capítulo 5 — *"convención: un solo core, IRQs enmascaradas"* — y el SMP
la rompe entera. La solución de este capítulo es deliberadamente
histórica: el **Big Kernel Lock**, el candado único con el que Linux
2.0 estrenó multiprocesador en 1996. Burdo, sí. Correcto, también. Y
pedagógicamente perfecto: separa "despertar los cores" de "hacer el
kernel concurrente de grano fino", que son dos problemas distintos.

## 19.1 Despertar un core: PSCI, el firmware amable

En la máquina virt no hay BIOS que valga: los cores secundarios nacen
APAGADOS y se encienden por **PSCI** (Power State Coordination
Interface), el estándar ARM que QEMU emula haciendo de firmware. Una
hiperllamada con buenos modales:

```text
hvc #0 con x0=CPU_ON (0xC4000003), x1=¿qué core?, x2=¿dónde empieza?, x3=un regalo
```

El core elegido aparece en `x2` con el MMU apagado y `x3` en la mano —
nosotros le regalamos el TOPE FÍSICO de su pila de kernel. Su rutina de
arranque es la del capítulo 1 en miniatura: las tablas de páginas ya
las construyó el core 0, así que solo carga TTBR/MAIR/TCR, enciende el
MMU, salta a la mitad alta... y se presenta a sus registros BANQUEADOS:
su interfaz de CPU del GIC, su banco de la PPI 30, y su timer CNTP —
porque el generic timer es por-core: cuatro cores, cuatro metrónomos.

## 19.2 El candado gigante

La regla del BKL cabe en un renglón: **todo el código del kernel corre
bajo UN lock global** — se adquiere al entrar por una excepción y se
suelta al volver a EL0. Dentro, el mundo sigue siendo el de siempre:
monoprocesador efectivo, todas las invariantes de 14 capítulos intactas
de golpe. Fuera (EL0), los cuatro cores corren agentes en paralelo de
verdad. Para un microkernel el trato es espléndido: el kernel solo
hace syscalls CORTAS (mandar un mensaje, cambiar de contexto); el
trabajo largo vive en agentes, que no necesitan el lock.

Lo sutil no es el lock — es su **propiedad, que viaja**. Un cambio de
contexto dentro del kernel hace que entre un contexto y salga OTRO:

```mermaid
sequenceDiagram
    participant C as CPU 2
    participant A as contexto A
    participant B as contexto B
    C->>A: excepción: ADQUIRIR lock
    A->>A: receive() → bloquearse
    A->>B: cpu_switch_to (el lock SIGUE tomado)
    B->>B: ...continúa su camino de kernel...
    B->>C: eret a EL0: SOLTAR lock
    Note over C: quien suelta no es quien tomó:<br/>la propiedad es de la CPU, no del contexto
```

Por eso el lock no puede ser un guard RAII en la pila: es un flag con
puntos de liberación explícitos — el final del manejador de traps, el
idle antes de dormirse, y uno más que costó un cuelgue descubrir.

## 19.3 La cicatriz: el recién nacido que no pagaba

Primer arranque SMP: los cuatro cores saludan... y el sistema se
congela antes del banner. La autopsia: un agente RECIÉN NACIDO (fork,
spawn) no sale a EL0 por el final de `trap_handler` — despega
directamente por `ret_to_user` con su TrapFrame fabricado a mano. Salía
a EL0 **con el candado gigante puesto**, y el primer syscall de
cualquier agente se quedaba girando para siempre contra sí mismo.

El arreglo es un trampolín de dos instrucciones (`first_ret_to_user`:
suelta el lock, despega), y la moraleja es la versión SMP de una regla
vieja: *enumera TODOS los caminos de salida del kernel; el lock hay que
soltarlo en cada uno, incluidos los que no parecen caminos*. Hermana de
la del TLS (cap. 12) — los estados implícitos siempre cobran.

Dos sutilezas más quedaron selladas: los `tlbi` ahora llevan el sufijo
`is` (*inner shareable*: la purga del TLB se difunde a los demás cores
— sin esto, el COW del cap. 12 sería una ruleta rusa), y una señal
fatal para un agente CORRIENDO en otro core ya no libera su dominio
bajo sus pies: queda pendiente y su propio tick ejecuta la sentencia.

## 19.4 Pruébalo

```sh
$ make run      # ahora con -smp 4
[kernel] core 3 en marcha
[kernel] core 1 en marcha
[kernel] core 2 en marcha
K$ spin
spin: 439 ms en el core 3
K$ spin | spin | spin | spin
spin: 457 ms en el core 1
spin: 462 ms en el core 3
spin: 459 ms en el core 0
spin: 463 ms en el core 2
```

Cuatro quemadores de CPU a la vez, cada uno en un core distinto, y cada
uno tarda lo MISMO que uno solo: paralelismo real, medido desde dentro
(las etapas de una tubería viven en paralelo — el truco del cap. 13 que
aquí se vuelve banco de pruebas). Y la tesis del modelo de actores,
demostrada en hardware: como los agentes solo comparten mensajes, el
paralelismo salió casi gratis — el candado gigante estrangula el
kernel, pero el kernel era pequeño. El ejercicio que queda es noble:
sustituir el BKL por locks de grano fino y medir cuánto importa.
