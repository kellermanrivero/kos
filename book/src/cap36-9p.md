# Capítulo 36 — 9P: el protocolo que llegó treinta años antes

La temporada virtio cierra con su joya temática. Los capítulos 33 a 35
demostraron que añadir un driver no toca el kernel; este demuestra
algo mejor: que la arquitectura entera de K OS — archivos como
conversación entre agentes — **ya existía en 1992**, y se llamaba
Plan 9.

## 36.1 Un sistema de archivos que es un protocolo

En Plan 9, de Bell Labs (los mismos que UNIX, a la segunda), todo
recurso es un árbol de archivos servido por **9P**: un protocolo de
mensajes petición/respuesta. `Twalk` camina una ruta, `Rwalk`
contesta; `Topen`/`Tread`/`Twrite` operan; `Tclunk` suelta. Cada
operación viaja con su *tag* de correlación y cada error vuelve como
`Rlerror` con su errno. ¿Te suena? Es el contrato FS de K OS — LOOKUP,
FREAD, FWRITE con sus `_R` y su `corr` — dibujado tres décadas antes.
El VFS del cap. 8 no inventó nada: redescubrió la forma que tiene esta
idea cuando se piensa hasta el final.

QEMU transporta 9P por una virtqueue (`virtio-9p`) y sirve del otro
lado un directorio real de tu Mac:

```sh
-fsdev local,path=target/hostshare,security_model=none,id=fs0 \
-device virtio-9p-device,fsdev=fs0,mount_tag=host
```

Hablamos el dialecto **9P2000.L** — la variante Linux, con errnos y
flags `open(2)` de verdad — porque su vocabulario ya es el nuestro.

## 36.2 El agente que casi no traduce

El agente ninep (slot 16) es un adaptador entre dos protocolos de
mensajes que se parecen como hermanos:

```mermaid
sequenceDiagram
    participant S as sh (cat /host/x)
    participant V as VFS
    participant P as agente ninep
    participant Q as QEMU (tu Mac)
    S->>V: READ_BIG {fd, grant}
    V->>P: FREAD_BIG {id, off, grant reexportado}
    P->>Q: Twalk → Tlopen → Tread (virtqueue)
    Q-->>P: Rread {bytes del archivo APFS}
    P->>P: gcopy: del Rread directo al grant
    P-->>V: FREAD_BIG_R {n}
    V-->>S: los bytes de tu Mac, en tu buffer
```

La columna izquierda y la derecha son el mismo idioma: mensajes con
correlación, errores en banda, datos a granel aparte. Lo único que el
agente aporta es contabilidad de nombres — el contrato FS usa ids sin
estado (como los inodos del ext2), 9P usa *fids* con estado (abres,
usas, sueltas) — y una decisión de diseño deliberada: **cero estado**.
Cada operación camina desde la raíz, abre, opera y hace `Tclunk`.
Lento y transparente, como un libro de texto; el caché de fids es el
ejercicio del lector, y la tabla de 16 rutas ya le deja el hueco.

El montaje entra por la tabla del cap. 29 con una línea: `host → slot
16`, preinstalado como `/disk`. El VFS no sabe que detrás hay un Mac;
sabe que hay un agente que contesta LOOKUP. Esa indiferencia es toda
la arquitectura.

## 36.3 La cicatriz que no fue: wc contra el laboratorio

Hubo susto. `wc /host/grande.txt` se colgó, y las órdenes siguientes
desaparecían sin ejecutarse. ¿El driver nuevo? ¿El camino grande? Se
instrumentó el agente con huellas... que nunca se imprimieron: el
mensaje jamás llegaba. Diagnóstico final: `wc` **lee stdin** e ignora
sus argumentos — llevaba esperando el teclado todo el rato, comiéndose
las órdenes siguientes como entrada. El mismo wc que en el cap. 29
imprimió "1 4 29" contando el mensaje de error de otro. Dos lecciones
viejas, recobradas: conoce tus herramientas antes de culpar a tu
código, y el síntoma "se cuelga" tiene más sospechosos que el
sospechoso nuevo. `cat /host/grande.txt | wc` — por la tubería, como
el wc manda — contó 800 líneas y 31.200 bytes exactos.

## 36.4 Pruébalo

```sh
K$ ls /host
desde-el-mac.txt
K$ cat /host/desde-el-mac.txt
Hola desde tu Mac: este archivo NO vive en ninguna imagen de disco.
K$ echo hola desde K OS > /host/saludo.txt
K$ mkdir /host/nuevo
```

Y ahora abre `target/hostshare/` en tu Mac: `saludo.txt` está ahí,
con tu frase dentro, y el directorio `nuevo` también. Sin imágenes de
disco, sin `make redisk`, sin reiniciar: editas a un lado, aparece al
otro. El flujo de trabajo del proyecto acaba de cambiar para siempre.

## 36.5 La temporada, cerrada

Cuatro drivers en cuatro capítulos: la entropía (33), el teclado (34),
la pantalla (35) y la carpeta compartida (36). Inventario acumulado de
cambios al kernel: cuatro sondeos de device id, cuatro líneas de
manifiesto, una syscall traducida. Ningún registro MMIO, ninguna
virtqueue, ningún byte de protocolo. La pregunta del §18.4 — ¿puede un
driver ser un actor? — ya no es una pregunta: es el `ls` de
`agents/`. Y el veredicto de la historia quedó escrito en este último
capítulo: cuando Bell Labs pensó los archivos hasta el final, le
salieron mensajes. A nosotros también.
