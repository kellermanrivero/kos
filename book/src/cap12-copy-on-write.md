# Capítulo 12 — Copy-on-write: el fork que no copia

El epílogo prometía una lista de deudas "en orden de cuánto aprenderías
pagándolas", y esta era la primera: **copy-on-write en fork**. El clásico
entre los clásicos. Hasta ahora, `fork()` copiaba el espacio de
direcciones entero, página a página — honesto, correcto y despilfarrador:
el shell forkea para CADA comando, el hijo vive milisegundos antes del
`execve`... y aun así pagábamos el megabyte completo del padre.

## 12.1 La apuesta: casi nadie escribe

La observación que funda el COW es estadística: tras un fork, la inmensa
mayoría de las páginas **no se escriben nunca más** por ninguno de los
dos. El hijo hace `execve` enseguida (adiós a todo su dominio), y el
padre sigue leyendo su código y su heap como si nada. Copiar por
adelantado es pagar por un futuro que casi nunca llega.

La jugada: no copiar NADA. Padre e hijo comparten los mismos marcos
físicos, y las páginas que eran escribibles se degradan a solo-lectura
con una marca — el bit COW. El MMU se convierte en nuestro vigilante
gratuito: la primera escritura de cualquiera de los dos dispara un
*permission fault*, y SOLO entonces el kernel copia esa página.

```mermaid
flowchart LR
    subgraph antes["fork ANSIOSO (cap. 9)"]
        P1["padre<br/>260 páginas"] -->|"copiar 260 marcos<br/>~1 ms"| H1["hijo<br/>260 páginas propias"]
    end
    subgraph ahora["fork COW (este capítulo)"]
        P2["padre"] -.->|"compartir, marcar RO+COW<br/>~12 marcos (tablas)"| H2["hijo"]
        P2 --- M(("los MISMOS<br/>marcos"))
        H2 --- M
    end
```

## 12.2 El bit 55: software manda

Un descriptor de página AArch64 reserva los bits 55-58 **para el
software**: el hardware los ignora olímpicamente. Ahí guardamos nuestra
marca ([`kernel/src/aspace.rs`](https://github.com/kellermanrivero/virtuos)):

```rust
const PTE_COW: u64 = 1 << 55; // página escribible disfrazada de RO por fork
```

La distinción importa: cuando llegue el fault, el kernel necesita saber
si esa página de solo-lectura es *legítimamente* RO (el `.text`, el
initramfs — escribirla es delito) o si es una escribible **disfrazada**
(escribirla es la señal de que toca copiar). El bit COW es esa memoria.

## 12.3 ¿De quién es este marco? El contador de dueños

Compartir marcos rompe una invariante que era implícita: "un marco, un
dueño, se libera cuando su dominio muere". Ahora un marco puede tener 2,
3, N dueños (el hijo puede forkear a su vez). La solución es un contador
de referencias — con un truco de economía
([`kernel/src/mm/shared.rs`](https://github.com/kellermanrivero/virtuos)):
el mapa **solo contiene marcos con 2+ dueños**. Un marco normal (un
dueño) no aparece; la pregunta más frecuente — "¿soy el único?" — es un
miss barato en un árbol casi vacío.

```rust
pub fn release(&mut self, pa: u64) -> bool {
    match self.owners.get_mut(&pa) {
        None => true,              // único dueño: libéralo de verdad
        Some(n) => {
            *n -= 1;
            if *n == 1 { self.owners.remove(&pa); } // vuelve a la normalidad
            false
        }
    }
}
```

`Drop` de un `AddrSpace` ya no libera a ciegas: pregunta primero
(`release`), y solo el último dueño devuelve el marco al bitmap del
capítulo 4.

## 12.4 Las dos mitades: `duplicate` y `break_cow`

**La mitad del fork** (`duplicate`): recorre las hojas del árbol del
padre y, por cada página Normal, comparte el marco con el hijo e
incrementa dueños. Si era escribible, la degrada a `RO + COW` **en ambos
lados** — también en el padre, que es la mitad que se olvida fácil. Y al
final, el detalle que no perdona: `tlbi vmalle1`. El TLB del padre aún
recuerda permisos de escritura que acabamos de retirar; sin purga, su
próxima escritura NO haría fault y se colaría en la memoria "del hijo".

**La mitad del fault** (`break_cow`): el manejador de excepciones del
capítulo 3 por fin tiene un caso que no es pena capital:

```rust
// Data abort por ESCRITURA con fault de permiso: puede ser COW.
0x24 if esr & (1 << 6) != 0            // WnR: fue una escritura
    && (0x0d..=0x0f).contains(&(esr & 0x3f)) // permission fault L1-L3
    && crate::task::try_cow(read_sysreg!(far_el1)) => {}
```

Si la página tiene el bit COW, hay dos finales felices:

```mermaid
sequenceDiagram
    participant A as agente (EL0)
    participant MMU
    participant K as kernel (break_cow)
    A->>MMU: str x0, [página COW]
    MMU->>K: permission fault (ESR.WnR=1, FAR)
    alt quedan otros dueños
        K->>K: marco nuevo + copiar 4 KB<br/>dueños(viejo) -= 1
    else soy el último dueño
        K->>K: quitar RO+COW y ya<br/>(el otro copió antes, o murió)
    end
    K->>MMU: tlbi vaae1 (esa página)
    K-->>A: eret: la MISMA instrucción reintenta, y ahora pasa
```

El segundo final es la elegancia del esquema: si el hijo hizo `execve`
(soltó todo) y luego el padre escribe, no se copia nada — se le
devuelve el permiso a la página original. El fork completo acabó
costando **cero copias**.

Queda una sutileza de kernel: `AddrSpace::write()` — el puente POSIX
escribiendo el resultado de un `read()` en el buffer del agente — copia
por el mapa lineal del kernel, **saltándose los permisos de EL0**. Sin
cuidado, esa escritura se colaría en la copia del otro. Por eso `write()`
pregunta por el bit COW y rompe el compartir ANTES de copiar: el MMU
vigila a los agentes, pero al kernel lo vigila la disciplina.

## 12.5 La cicatriz: el TLS olvidado

Esta la cuenta el libro con especial cariño, porque el culpable llevaba
**cinco capítulos** suelto. Al probar COW, el shell empezó a morir con
un *translation fault* en `0x52068c`... una dirección que el shell jamás
mapeó. El volcado del page walk mostraba un agujero quirúrgico: una sola
entrada L3 a cero, el resto del árbol intacto. ¿Doble free? No — la
instrumentación juró que no. ¿Contador de dueños roto? Tampoco.

La pista estaba en el ELR: la instrucción culpable era
`ldr w25, [x0]` justo después de `bl __errno_location`. **Errno vive en
el TLS**, y el puntero TLS de AArch64 es el registro `TPIDR_EL0`... que
el kernel **nunca conmutaba**. Cada binario musl fija su TLS al
arrancar, y el último en hacerlo se lo imponía a todos los demás: el
errno del shell aterrizaba en el TLS de quien hubiera corrido último.

¿Por qué no explotó en el capítulo 7? Porque todos nuestros binarios
eran gemelos: `main_tls` caía en `0x420xxx` en todos, una página que
todos tenían mapeada. Los procesos llevaban meses escribiéndose el errno
unos a otros — **en silencio**. Hasta que `cow.c`, con su buffer de 1 MB
en el BSS, empujó su `main_tls` hasta `0x520638`: la primera dirección
TLS que los demás NO tenían mapeada. El COW no creó el bug; le quitó el
silenciador.

La moraleja va en la lista de las grandes: *todo registro que EL0 puede
escribir es estado del agente, y el estado del agente se conmuta con el
agente*. Tres líneas en `schedule()` y una en `exec` (el TLS del
programa anterior no sobrevive a la metamorfosis) cerraron el caso.

## 12.6 Pruébalo

`cow.c` mide el antes y el después con una syscall nativa de
instrumentación (`MEM_INFO`, marcos libres del kernel):

```sh
$ make run
K$ cow
cow: el fork costo 12 marcos; escribir 256 paginas costo 256
cow: la memoria del padre esta intacta (1 MB de 'A')
```

Léelo como un recibo: el fork de un proceso de ~270 páginas costó **12
marcos** (las tablas del hijo y poco más — antes costaba las 270);
escribir 256 páginas costó **exactamente 256 marcos** (un fault, una
copia, ni una más); y el padre conserva su megabyte de `'A'` aunque el
hijo lo pintarrajeó de `'B'`. La apuesta estadística, auditada.
