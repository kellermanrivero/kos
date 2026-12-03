# Epílogo

Haz el viaje completo una vez más, con el dedo sobre el mapa:

`make run` → QEMU carga una imagen con cabecera Linux (cap. 1) → el
kernel lee el Device Tree (2), enciende GIC y timer (3), levanta el MMU y
se muda a la mitad alta (4) → nacen los agentes (5) y sus mailboxes (6) →
el boot image puebla el sistema: PEA, VFS, tty, ramfs, silo, blk, ext2
(7–10) → init lanza el shell (9) → tecleas `cat /disk/README` y cinco
dominios de protección conversan para traerte 130 bytes de un disco
VirtIO (10). Y si un actor se estrella, un supervisor lo reencarna (11).

Un microkernel de agentes, en Rust, con un POSIX de incógnito encima. El
repositorio y este libro son la misma cosa; el `git log` es el índice.

## Lo que K OS es

- **Un kernel pequeño de verdad**: planificador, dominios, mailboxes,
  IRQ-como-mensaje, el puente POSIX. Todo lo demás — archivos, discos,
  consola, procesos, supervisión — es espacio de usuario reiniciable.
- **Una demostración de la tesis de los actores**: cada pieza del sistema
  es un bucle `receive → actualizar estado → responder`. El `from`
  firmado por el kernel es toda la seguridad que el VFS necesita.
- **Un sistema honesto**: cada atajo está confesado en su capítulo, y
  casi todos los remedios son ejercicios de espacio de usuario.

## La lista honesta de lo que falta

En orden aproximado de "cuánto aprenderías haciéndolo". Las deudas que
el libro ya pagó quedan tachadas, con su capítulo:

1. ~~**Copy-on-write en fork**~~ — pagada en el **capítulo 12** (y de
   regalo destapó el bug del TLS sin conmutar).
2. ~~**Pipes y herencia de descriptores**~~ — pagada en el **capítulo
   13**: tabla de fds por proceso, archivos abiertos con refcount, ring
   buffers con aparcamiento, y el recolector de agentes muertos.
3. ~~**Señales**~~ — pagada en el **capítulo 14**: handlers con sigpage
   (el vdso de bolsillo), muerte inmediata por defecto, y el Ctrl-C
   repartido por el PEA con genealogía. Queda EINTR como ejercicio.
4. ~~**Transferencia masiva de datos**~~ — pagada en el **capítulo 15**:
   grants encadenados a la MINIX, 340× medidos. Quedan de ejercicio el
   caché de bloques en ext2 y la escritura.
5. ~~**cwd y `cd`**~~ — pagada en el **capítulo 16**: el estado por dueño
   en el VFS, la normalización de rutas, y el porqué eterno de que `cd`
   sea un builtin.
6. ~~**virtio-net**~~ — pagada en el **capítulo 17**: dos virtqueues,
   ARP + IPv4 + UDP en el agente, y `dns example.com` contra tu resolver
   real. TCP queda como el ejercicio estrella.
7. **SMP** — despertar los otros cores (`sev`), un lock de verdad en el
   planificador, y el modelo de actores demostrando por qué escala.
8. ~~**El silo adulto**~~ — pagada en el **capítulo 18**: desactivación
   LRU con almacén de estado, links que comparten destino, y el
   supervisor que sabe rendirse. Monitores y almacén externo quedan de
   ejercicio; la pregunta del driver-actor, abierta pero ya de
   ingeniería (§18.4).

## Las cicatrices, coleccionadas

Si solo te llevas una página del libro, que sea esta: los accesos
desalineados con el MMU apagado (2), las entradas de la tabla de vectores
que no caben en 128 bytes (3), el idle que se colaba en el round-robin y
hundió el IPC a 100 mensajes/s (6), los segmentos ELF que comparten
página (7), el `.bss` que cayó en una página ejecutable (8), el TLB que
recuerda el programa anterior tras exec (9), el dispositivo virtio
escondido en el último slot con su offset dentro de página (10), los
contadores que pisaron la carga útil del mensaje (11), el TPIDR_EL0
sin conmutar que dejó a cada proceso escribiendo su errno en el TLS de
otro — en silencio durante cinco capítulos (12), el READ aparcado de
un muerto comiéndose la siguiente línea del teclado (14), y el wakeup
perdido del driver de red: la respuesta ya estaba en el anillo,
anunciada por una notificación que otro bucle se había tragado (17).
Ningún manual los cuenta; todos los sistemas reales los tienen.

Gracias por llegar hasta aquí. Ahora rompe algo y arréglalo: es tuyo.
