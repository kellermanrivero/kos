# Hilos: dos corazones en una casa

Este capítulo disuelve, a petición expresa, el invariante más viejo del
libro. Desde el capítulo 5, la ecuación de la casa era: **un agente = un
dominio + un contexto + un buzón**, uno a uno a uno. De ahí salía el
aislamiento, la seguridad del `from` firmado, la tesis entera. Y un
hilo es, por definición, la ruptura de ese matrimonio: dos contextos de
ejecución compartiendo un dominio.

El lector preguntó primero lo correcto: ¿no se puede en espacio de
usuario, con corrutinas, sin tocar el kernel? Recorrimos el callejón
entero (y quedó en la conversación del libro como merece): las
corrutinas no pueden cumplir el contrato de `clone` porque una syscall
bloqueante congela al proceso entero — el hilo B que iba a destapar la
tubería jamás corre si vive dentro del preso. Y musl no coopera: su
`pthread_create` emite `clone()` directo al kernel; no hay dónde
inyectar una biblioteca en binarios ya compilados. La conclusión
honesta: **el 10% de los hilos que es ejecución pura no puede salir del
kernel, porque ejecutar es lo único que solo el planificador sabe
hacer**. El otro 90% — grupos, join, muerte, descriptores — sí es
política, y se fue a donde va la política en esta casa.

## El mecanismo: ~80 líneas de kernel

1. **La vista prestada.** Un `AddrSpace` nuevo con las MISMAS tablas
   del líder y cero propiedad: su Drop no libera nada (los marcos son
   del líder y caerán con él). Todo el código existente — read, write,
   walk, el cargador de faults — funciona sin cambios sobre la vista.
2. **El ASID del líder.** Dos hilos comparten tablas; si cada uno
   llevara su ASID, el TLB guardaría traducciones duplicadas y cada
   `break_cow` exigiría purgas cruzadas. Con el MISMO ASID, el TLB es
   coherente entre hermanos *gratis* — la decisión más rentable del
   capítulo.
3. **`spawn_thread`**: el TrapFrame del padre con x0=0, la pila que
   trae el clone, y el TLS de CLONE_SETTLS en TPIDR (que conmutamos
   por agente desde la cicatriz del cap. 12 — los hilos lo heredan
   resuelto). El planificador ni se entera: ya repartía agentes, y
   dos agentes que comparten tablas le dan exactamente igual. SMP
   real en los 4 cores, sin una línea nueva de scheduler.
4. El fault COW de un hilo se anota en el inventario del líder (la
   vista no posee marcos y los fugaría), y `mmap`/`brk` de cualquier
   hilo operan sobre el cursor del líder — dos hilos mapeando a la vez
   no deben pisarse la base.

## La política: donde siempre

- **El puente**: `clone(CLONE_THREAD)` reparte los tid que piden los
  flags (PARENT_SETTID, CHILD_SETTID) y apunta el CLEARTID.
  `getpid` devuelve el líder; `gettid`, el slot propio.
- **El VFS**: un hilo no TIENE descriptores — `THREAD_OF[i]` aliasa su
  mundo al del líder (fds y cwd), y su muerte suelta el alias sin
  cerrar nada: la tabla es del grupo.
- **El PEA**: contabilidad de quién es hilo de quién, hijos de un hilo
  registrados al PROCESO (POSIX manda), el wait4 de cualquier hilo
  espera por los hijos del grupo (y la respuesta vuelve al hilo
  concreto que preguntó), y `exit_group` ejecuta a los hermanos.
- **El futex ya estaba pagado**: el de sondeo del capítulo 43. Y aquí
  la medición sorprendió: 8000 incrementos de un contador bajo mutex,
  cuatro hilos en cuatro cores — **0.037 segundos**. Con paralelismo
  real, el spin optimista de musl casi siempre gana; el futex es la
  red de seguridad, no el peaje. (Con un solo core la historia es
  otra: cada contención duerme ~10 ms, y el mismo examen tarda
  segundos. El futex con colas de espera sigue siendo el ejercicio
  44.1 — ahora con números que lo justifican.)

## La cicatriz: el candado y el funeral

El examen de fuego se colgó. Cuatro hilos nacidos, saludando... y el
proceso entero petrificado. El strace de la casa (quinta salida) mostró
a TODOS — padre e hilos — esperando en un futex sobre la dirección
`0x4207b8`, un global de musl, a que dejara de valer... `0x15`. **21.
El tid del primer hilo, que ya había muerto.**

Esa dirección es el candado de la lista de hilos de musl. Y su
protocolo de liberación es una de las piezas más finas de todo POSIX:
un hilo que muere no puede soltar el candado ÉL MISMO (si lo suelta y
muere después, hay una ventana donde el join libera su pila mientras
aún la pisa). Así que musl hace algo más elegante: justo antes de
morir, repunta su CLEARTID *al candado* — y es **el kernel** quien, al
ejecutar la muerte, escribe el 0 y lo libera. La muerte y la
liberación son el mismo acto atómico. Si el kernel no escribe ese 0,
el candado queda echado para siempre.

Nuestro kernel no lo escribía. No por no saberlo — el puente lo sabía
— sino porque el hilo moría POR OTRA PUERTA: el `svc 93` crudo lo
captura el despachador nativo, anterior al puente, el mismo de la
cicatriz del capítulo 37. **Tercera ejecución de la doctrina: dos
despachadores, una verdad.** El funeral es ahora una sola función
(`exit_agent`) y todas las puertas de la muerte pasan por ella.

(El mismo día, otra verdad a medias cobró factura: al volverse real el
`kill(-pgrp)` del capítulo 43, el `TIOCGPGRP`-sin-rellenar de la
consola convirtió el arranque de bash en un bucle infinito de SIGTTIN
auto-infligido. Mentira inofensiva + verdad nueva = veneno. El ioctl
dice ahora quién es el primer plano — y bash arrancó por primera vez
SIN su queja de job control.)

## El veredicto de la revancha

Con los hilos vivos, el tribunal de musl volvió a sentarse:
**113 de 141** — nueve exámenes del clúster pthread cayeron de golpe
(cond, tsd, sem_init, rwlock, once, exit-dtor, los TLS con hilos...).
Lo que resiste del clúster: la **cancelación** (pthread_cancel viaja
en una señal de tiempo real con unwinding — su propio examen, ejercicio
44.2), los mutex PI/robust (piden FUTEX_PI, que ni planeamos), y
sem_open (memoria compartida *con nombre*, pariente del ejercicio
42.4).

## Pruébalo

```sh
make run
K$ /host/bash --norc --noediting    # fíjate: ya no se queja del job control
bash-5.2# time /host/pth
counter=8000 (quiero 8000)  tls=34 (quiero 34)
```

## Ejercicios

- **44.1** El futex con colas: despertar de verdad en vez de sondear.
  Mide el examen de un solo core antes y después.
- **44.2** La cancelación: SIGCANCEL, los puntos de cancelación y el
  unwinding de musl. Cuatro exámenes esperan.
- **44.3** Handlers de señal compartidos de verdad entre hilos (hoy
  cada hilo copia la tabla al nacer; un sigaction posterior diverge —
  confesado).
- **44.4** exec desde un hilo: POSIX manda matar a los hermanos y
  quedarse solo. Hoy es territorio sin mapa.
