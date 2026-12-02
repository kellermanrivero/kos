# Capítulo 7 — Los agentes del sistema

Hasta ahora los "agentes" eran veinte líneas de ensamblador incrustadas en
el kernel. En este capítulo nace la sociedad de verdad: programas Rust
**compilados aparte**, cargados desde un **boot image**, viviendo en
identidades bien conocidas — y, como gran final, un binario de musl **sin
modificar** que imprime su primer `printf` sin sospechar que debajo no hay
un Linux sino una conversación entre actores.

## 7.1 El boot image: el huevo y la gallina

Los agentes del sistema viven en archivos... pero el sistema de archivos
*es un agente*. El ciclo se rompe igual que en Linux: un **initramfs** — un
archivo cpio que QEMU deja en RAM y anuncia en el nodo `/chosen` del DTB
(por eso la cabecera `Image` del capítulo 1 valía la pena). El formato cpio
`newc` es tan simple que el parser
([`kernel/src/cpio.rs`](https://github.com/kellermanrivero/virtuos)) cabe en
una pantalla: cabeceras ASCII en hexadecimal, nombre, datos, y una entrada
fantasma `TRAILER!!!` al final.

El kernel sabe lo *mínimo*: parsear el cpio, cargar un ELF y crear agentes.
El **manifiesto** ([`kernel/src/bootimg.rs`](https://github.com/kellermanrivero/virtuos))
dice qué va dónde:

| archivo | slot | papel |
|---|---|---|
| `boot/pea` | **1** | emulación POSIX (cascarón hasta el cap. 9) |
| `boot/vfs` | **2** | la centralita de archivos |
| `boot/tty` | **3** | driver del PL011 |

Los slots fijos son nuestras identidades "estilo Orleans": cualquier agente
sabe que el VFS *es* el 2, sin servicio de nombres. (El idle es el 0; los
programas POSIX reciben slots dinámicos del 4 en adelante.)

## 7.2 Agentes en Rust: el runtime de 100 líneas

Un agente del sistema es un binario `no_std` contra el crate compartido
`kos-abi` con la feature `user`
([`kos-abi/src/user.rs`](https://github.com/kellermanrivero/virtuos)): un
`_start` de tres instrucciones, los wrappers de syscall (`send`, `receive`,
`call`, `map_phys`...) y un panic handler que confiesa por la consola de
depuración. La forma canónica de todo agente es el bucle de actor:

```rust
#[no_mangle]
pub extern "C" fn umain(x0: u64) -> ! {
    let mut msg = Message::new(0);
    loop {
        let from = user::receive(ANY, &mut msg);
        match msg.tag { /* ... estado += mensaje; responder ... */ }
    }
}
```

Estado privado, un buzón, reaccionar a mensajes: Erlang lo llamaría
`gen_server`; nosotros, un martes.

### El primer driver en EL0

El agente **tty** ([`agents/tty/src/main.rs`](https://github.com/kellermanrivero/virtuos))
estrena los privilegios de driver: el kernel le pasa en `x0` la física de
la UART (del DTB), él la mapea en su dominio con `map_phys` (nueva syscall,
solo para agentes del boot image: entrada de tabla con memoria **Device**)
y desde entonces el PL011 es *suyo*: espera `FR.TXFF`, escribe `DR`, igual
que el kernel del capítulo 1 — pero desde EL0, expulsable y reiniciable.

El **VFS** de este capítulo es deliberadamente tonto: sabe que los fd 1 y 2
son la consola y reenvía los `WRITE` al tty, anotando en `corr` quién
preguntó para devolverle la respuesta. En el capítulo 8 aprenderá rutas,
montajes y descriptores; la *forma* — una centralita de mensajes — ya es la
definitiva.

## 7.3 El puente POSIX

La pieza nueva del kernel ([`kernel/src/abi.rs`](https://github.com/kellermanrivero/virtuos)):
si un agente hace `svc` con `x8 < 0x1000`, no está hablando K OS — está
hablando **Linux**. El puente traduce:

```mermaid
sequenceDiagram
    participant H as hello (musl, EL0)
    participant B as kernel (puente)
    participant V as VFS (agente 2)
    participant T as tty (agente 3)
    H->>B: svc writev(1, iov, 2)
    B->>B: leer iovecs y datos del dominio de hello
    B->>V: Message{WRITE, fd=1, 32 bytes} (firmado: from=hello)
    Note over B,H: hello queda bloqueado en krecv(VFS)
    V->>T: reenvío (corr = hello)
    T->>T: bytes → PL011
    T->>V: WRITE_R {32}
    V->>B: WRITE_R → despierta a hello
    B->>H: eret con x0 = bytes escritos
```

El truco de implementación: el puente corre *en el contexto del agente
llamador*, así que reutiliza la maquinaria del capítulo 6 tal cual —
`ksend`/`krecv`, las variantes de `send`/`receive` que operan "en nombre
de" el agente actual con mensajes fabricados por el kernel. El puente es,
literalmente, **el stub de libc ejecutado en el kernel**: musl queda intacto
y los agentes mandan.

Para `hello` bastó un puñado de syscalls: `writev` (stdio escribe así),
`ioctl` (musl pregunta si stdout es terminal: "sí"), `brk` (el heap de
stdio: ahora cada agente POSIX tiene su brk, páginas reales de
`alloc_map`), `set_tid_address` (un stub honesto) y `exit_group`. Todo lo
demás responde `-ENOSYS`... y se **loguea con nombre**: ese log es la
herramienta número uno para traer una libc a un kernel nuevo.

## 7.4 Tres emboscadas de bajo nivel

**La pila de musl.** Un binario Linux no empieza en `main`: `_start` espera
en `sp` un contrato exacto — `argc`, `argv`, `envp`, y el **auxv** con
`AT_PAGESZ` y `AT_RANDOM` apuntando a 16 bytes reales (el stack protector
los lee; si apuntan a basura, el síntoma es un crash críptico lejos del
culpable). [`kernel/src/ustack.rs`](https://github.com/kellermanrivero/virtuos)
construye esa imagen — y se testea **en el host**, que es donde quieres
depurar un layout de punteros, no a golpe de reinicio de QEMU.

**Los registros que el kernel no ve.** El `memcpy` de musl usa NEON desde
la primera instrucción. Dos consecuencias: hay que abrir el coprocesador a
EL0 (`CPACR_EL1.FPEN`), y los 512 bytes de `q0–q31` pasan a ser estado del
agente. La jugada elegante la regala el capítulo 2: como el kernel es
**softfloat**, jamás toca esos registros — así que no se salvan en cada
trap, solo **al cambiar de agente** (`fp_save`/`fp_restore`, las únicas
rutinas FP del kernel, escritas a mano con su propia directiva `.arch`).

**Segmentos que comparten página.** El primer arranque murió con
`instruction abort` en la entrada del tty. ¿Causa? Su ELF trae `.text` (RX,
0x3b0 bytes) y `.rodata` (R) **en la misma página**, y el cargador —
mapeando por segmento — pisaba la página del código con un marco nuevo de
solo-lectura. El cargador correcto calcula primero la **unión de permisos
por página**, mapea una vez, y vuelca después. Todo cargador de ELF del
mundo tiene esta cicatriz; ahora el nuestro también.

## 7.5 Pruébalo

```sh
$ make run
```

```text
[kernel] agente 1 cargado de boot/pea (68936 bytes)
[kernel] agente 2 cargado de boot/vfs (75400 bytes)
[kernel] agente 3 cargado de boot/tty (86704 bytes)
[kernel] /bin/hello cargado como agente 4

hola desde /bin/hello: un binario musl corriendo sobre agentes
stderr tambien funciona
[kernel] POSIX exit(0) del agente 4
```

Esas dos líneas sin prefijo `[kernel]` son historia: cada carácter cruzó
cuatro dominios de protección. Compila `hello.c` con cualquier
`aarch64-linux-musl-gcc -static` del mundo: no hay un solo `#ifdef KOS`.

> **Para experimentar:** añade a `hello.c` una llamada a `getpid()` y mira
> el log de syscall desconocida con su nombre. Mata al tty (hazle hacer
> panic al tercer WRITE) y observa qué muere (hello se queda esperando) y
> qué no (el kernel, impasible) — en el capítulo 11 un supervisor
> convertirá esa espera en un reinicio.

Falta que los programas puedan *leer*: archivos del initramfs y teclado.
Eso exige un VFS adulto y los dos agentes que le faltan a la mesa: ramfs y
el tty con entrada. Capítulo 8.
