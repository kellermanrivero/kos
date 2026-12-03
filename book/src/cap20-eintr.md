# Capítulo 20 — EINTR: interrumpir sin dejar fantasmas

El capítulo 14 confesó su límite con precisión: *"con handler y
bloqueado, la señal espera a que la syscall termine"*. Hoy se paga esa
deuda — y resulta que despertar al dormido es la parte FÁCIL. La parte
difícil es la pregunta que UNIX lleva respondiendo desde los 70: ¿qué
pasa con la petición que quedó a medias?

## 20.1 Despertar: tres líneas

El mecanismo base es corto. `post()` ya mataba al instante si la señal
era letal; ahora, si hay handler y la víctima duerme en un
`receive`/`send` del kernel, la pone Ready. El durmiente despierta
dentro de su bucle de `krecv`, no encuentra correo, y ANTES de volver a
dormirse pregunta: ¿hay una señal pendiente *que vaya a hacer algo*?
(un handler, o la muerte — las ignoradas no justifican interrumpir a
nadie). Si la hay, devuelve un mensaje sintético `TAG_INTR` y la
syscall reporta `-EINTR`. El handler corre al salir del trap, como
siempre.

## 20.2 El problema real: la réplica rancia

Pero el puente POSIX no estaba simplemente "dormido": estaba a mitad de
un RPC. Su petición vive APARCADA en el VFS o en el tty (cap. 13: los
servidores aparcan lo que no pueden atender). Si el proceso se marcha
con su `-EINTR` y la petición queda viva, el desastre llega con
retraso: el usuario teclea una línea, el tty la entrega al read
muerto... y la respuesta aterriza en el buzón del proceso, donde el
SIGUIENTE RPC la confundirá con la suya. Correo de un pasado que ya no
existe, envenenando el futuro.

La cura es una **danza de cancelación** de tres pasos, construida
entera sobre la garantía FIFO de los buzones (cap. 6):

```mermaid
sequenceDiagram
    participant P as puente (proceso)
    participant V as VFS
    participant T as tty
    P->>V: READ (y a dormir)
    Note over P: señal → krecv devuelve TAG_INTR
    P->>V: RPC_ABORT
    V->>V: purgar aparcados en pipes
    V->>T: TTY_CANCEL (si la petición vive allí)
    V-->>P: RPC_ABORT_R
    Note over P: drenar hasta ABORT_R:<br/>todo lo anterior es réplica rancia
```

El drenaje es el paso elegante: como el buzón es FIFO, **todo lo que el
VFS envió antes del acuse es, por construcción, la réplica de la
petición interrumpida** — se tira sin mirar. Y un giro más: si durante
el drenaje aparece la réplica original completa... es que la operación
SÍ se hizo. Entonces el puente la devuelve como si nada y la señal
simplemente espera su turno al salir del trap. Nada se pierde, nada se
duplica: el `write()` interrumpido reporta los bytes que de verdad
entraron (escritura parcial, como manda POSIX), nunca uno de más.

Quedaba una carrera fina: el tty puede responder al read viejo ANTES de
procesar su `TTY_CANCEL`. Por eso el VFS lleva una contabilidad mínima
por proceso — "tiene una petición de consola en vuelo" / "fue
cancelada" — y tira la réplica marcada cuando cruza de vuelta. El PEA
baila la misma danza para el `wait4` interrumpido.

## 20.3 Quién puede ser interrumpido (y quién jamás)

La interrupción es exclusiva de quien puede recibir señales: los
procesos POSIX. Los agentes del sistema son inmunes a señales (cap. 14)
— su `receive` nunca devolverá EINTR, y sus avisos críticos (los
póstumos del exit, el FD_FORK de un fork ya consumado) usan variantes
`_raw` que no se interrumpen: un fork a medias no es un fork. Y
`SA_RESTART` se ignora, confesado: en esta casa, la syscall
interrumpida devuelve EINTR y el programa decide — reintentar es
exactamente un bucle alrededor de la llamada.

## 20.4 Pruébalo

```sh
K$ eintr
eintr: bloqueado leyendo el teclado; pulsa Ctrl-C
^C
[eintr] handler ejecutado en mitad del read
eintr: read() devolvio -1 con errno=EINTR — la senal gano
K$ echo la linea es mia
la linea es mia                 ← sin fantasmas: la línea es del shell
```

La última línea es el verdadero test: en el capítulo 14, un read muerto
se comía la siguiente línea tecleada. Aquí la cancelación la rescató.
`cat` + Ctrl-C (sin handler: muerte) y `sigdemo` (handler en pleno
cálculo) siguen funcionando igual — tres destinos distintos para la
misma tecla, cada uno en su capítulo.
