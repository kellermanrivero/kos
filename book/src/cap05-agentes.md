# Capítulo 5 — Agentes

Todo lo construido hasta aquí — excepciones, MMU, allocators — era
infraestructura para este momento: crear a los **habitantes** del sistema y
ponerlos a correr en EL0, cada uno convencido de tener la máquina para él
solo. En un UNIX este capítulo se llamaría "procesos". Aquí no: lo que el
kernel de K OS ofrece es el **agente**, y la diferencia es más que un nombre.

## 5.1 Qué es (y qué no es) un agente del kernel

Del lado del kernel, un agente son tres cosas
([`kernel/src/task.rs`](https://github.com/kellermanrivero/virtuos)):

```rust
pub struct Agent {
    pub id: AgentId,            // identidad estable
    pub state: State,           // Ready | Running | Dead
    pub ctx: Context,           // su vida en el kernel, congelada
    pub aspace: Option<AddrSpace>, // su dominio: las tablas de TTBR0
    kstack_pa: u64,             // su pila de kernel
}
```

Nótese lo que **no** hay: ni descriptores de archivo, ni pid, ni directorio
de trabajo, ni uid, ni señales. Todo eso es vocabulario POSIX, y en K OS el
POSIX es un disfraz que se pondrá *encima* (capítulo 9), administrado por un
agente más. El kernel solo conoce dominios que ejecutan y — a partir del
capítulo 6 — se mandan mensajes. La tabla entera de agentes cabe en la cabeza:
un array de 64 slots y un índice `CURRENT`.

## 5.2 El dominio: TTBR0 tiene dueño

Cada agente posee un árbol de tablas de páginas para la mitad baja
([`kernel/src/aspace.rs`](https://github.com/kellermanrivero/virtuos)). La
API es deliberadamente pequeña: `map` (una página, con permisos `UserCode`,
`UserData` o `UserRo`), `alloc_map` (pide marcos y los mapea) y `write`
(copia datos del kernel al dominio, caminando las tablas). Los bits de cada
entrada cuentan la política de seguridad completa:

- `AP_EL0`: visible desde EL0 (sin él, página solo-kernel).
- `UXN`/`PXN`: el agente no ejecuta sus datos; **el kernel jamás ejecuta
  páginas de agente** (PXN siempre puesto — media clase de exploits muere ahí).
- `nG` (*not Global*): la traducción queda etiquetada con el **ASID** del
  agente en el TLB. Al cambiar de agente cambiamos `TTBR0 = tablas | ASID<<48`
  y el TLB distingue las traducciones de cada uno: **cero flushes** en cada
  cambio de contexto.

El mapa de un agente de este capítulo es minimalista: una página de código en
`0x40_0000`, una de pila bajo `0x8000_0000`, y el vacío alrededor.

## 5.3 El cambio de contexto: dos niveles de congelación

El truco mental de todo kernel multitarea: cada agente tiene **dos** estados
guardables, y se congelan en momentos distintos.

1. **Su vida en EL0** — se congela *sola* cada vez que entra una excepción:
   es el TrapFrame del capítulo 3, aparcado en la pila de kernel del agente.
2. **Su vida en el kernel** — si el kernel decide cambiar de agente a mitad
   de atender su trap, hay que congelar *también* ese hilo de ejecución del
   kernel: los registros callee-saved, el `sp` y el `lr`. Eso es `Context`,
   y lo salva/restaura `cpu_switch_to` (30 líneas de ensamblador en
   [`vectors.s`](https://github.com/kellermanrivero/virtuos)).

```mermaid
sequenceDiagram
    participant A as agente A (EL0)
    participant K as kernel (pila de A)
    participant K2 as kernel (pila de B)
    participant B as agente B (EL0)
    A->>K: tick del timer (TrapFrame de A ya en su kstack)
    K->>K: schedule(): A pasa a Ready, TTBR0 ← B
    K->>K2: cpu_switch_to(A.ctx, B.ctx) — cambia sp
    K2->>B: desenrollar la pila de B → kernel_exit → eret
    Note over B: B corre... hasta su próximo tick
    B->>K2: tick
    K2->>K: cpu_switch_to(B.ctx, A.ctx)
    K->>A: el kernel de A "despierta" dentro de schedule(),<br/>retorna, kernel_exit, eret: A ni se enteró
```

La elegancia está en que `cpu_switch_to` "retorna" — pero retorna **en otra
vida**: al `ret` final, el `lr` cargado es el del agente entrante, que o bien
continúa su propio `schedule()` a medias, o bien (si es nuevo) aterriza en
`ret_to_user`: un TrapFrame fabricado a mano por `spawn()` y un `eret` hacia
su primera instrucción.

## 5.4 Expropiación: el tick manda

El planificador es round-robin puro: al siguiente `Ready`, sin prioridades ni
métricas. La parte interesante es **cuándo**: el handler del timer no cambia
de agente; solo deja una nota (`NEED_RESCHED`). El cambio ocurre al final del
camino de la IRQ **solo si veníamos de EL0** — con el TrapFrame del agente ya
completo y consistente. Interrumpir al propio kernel a mitad de una
estructura a medio actualizar es el tipo de bug que cuesta semanas; K OS,
como tantos kernels educativos, simplemente no expropia al kernel.

La concurrencia del planificador se apoya en una regla de la casa (un core):
*todo acceso a la tabla de agentes ocurre con las IRQ enmascaradas* — gratis
en contexto de trap (la CPU las enmascara al entrar), explícito en el idle.
El agente 0 es precisamente eso: el contexto de arranque convertido en
**idle**, un bucle de `schedule(); wfi` que solo corre cuando nadie más puede.

## 5.5 La primera syscall (embrión del puente POSIX)

Un agente en EL0 no puede imprimir: la UART es del kernel. Su única puerta es
`svc #0` — la excepción síncrona EC=0x15. El despacho de
[`trap/mod.rs`](https://github.com/kellermanrivero/virtuos) lee el número de
syscall de `x8` (la convención de Linux en AArch64, que musl usará tal cual
en el capítulo 7) y de momento atiende dos: `1000` (imprime el carácter de
`x0`; nuestra "syscall de depuración") y `93` — **exit**, con el número
auténtico de Linux desde el primer día.

Y los faults: si un agente toca memoria ajena, el fault llega por el grupo
EL0 de la tabla de vectores, el kernel lo diagnostica... y mata **solo al
agente** (`exit_current`), no al sistema. Compárese con el capítulo 3, donde
un data abort era pánico global: el aislamiento ya rinde.

> Un detalle de guerra: la primera versión de la syscall 1000 "devolvía" 0
> escribiendo `frame.x[0] = 0` — machacando la letra que el agente guardaba
> en `x0`. Resultado: "AB" y luego silencio eterno (los agentes seguían
> imprimiendo... el carácter `\0`). En un TrapFrame, **escribir x0 es hablar
> por la boca del agente**; conviene saber cuándo callar.

## 5.6 Pruébalo

Los dos agentes de demostración comparten el mismo código (ensamblador
position-independent embebido en el kernel): `svc` para imprimir "su" letra —
que el kernel les dejó en `x0` al fabricar su TrapFrame inicial — y un bucle
de pausa. `make run`:

```text
[kernel] agentes 1 y 2 creados; cediendo la CPU...

ABABABBABAABBAABABBABABABABAABBABABABAB...
```

Cada letra es un viaje completo: EL0 → `svc` → vector → TrapFrame → despacho
→ UART → `eret` → EL0. Y cada alternancia A↔B es el timer expropiando: dos
dominios, dos pilas de kernel, un cambio de TTBR0 con ASID.

> **Para experimentar:** comenta `task::maybe_resched()` en el handler de
> IRQ y mira la salida: "AAAAAA..." para siempre — sin expropiación, el
> primero en llegar se queda la CPU (así se sentía la multitarea cooperativa
> de Windows 3.1). Sube los agentes a cuatro letras. Haz que la demo toque
> la dirección `0x0` y ve morir al agente, solo, con diagnóstico.

Tenemos agentes aislados corriendo a la vez. Pero están *mudos*: no pueden
colaborar, solo coexistir. El próximo capítulo les da la voz — el mailbox —
y con ella el corazón del microkernel.
