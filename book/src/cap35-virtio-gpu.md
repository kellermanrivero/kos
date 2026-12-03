# Capítulo 35 — virtio-gpu: la pantalla también es un agente

Treinta y cuatro capítulos de sistema operativo y ni un píxel. Hoy K OS
estrena pantalla — y el driver que la gobierna confirma una sospecha
que el libro llevaba incubando: de todo el catálogo VirtIO, la GPU es
el dispositivo que más se parece a un agente.

## 35.1 Una pantalla que se gobierna por mensajes

virtio-gpu **no es un framebuffer mapeado**. No hay una región mágica
donde escribes bytes y aparecen colores. Hay una virtqueue de control
por la que viajan *comandos con respuesta* — exactamente un
`receive → responder` visto desde fuera:

| Comando | En cristiano |
|---|---|
| `GET_DISPLAY_INFO` | "¿cuántas pantallas hay y cuánto miden?" |
| `RESOURCE_CREATE_2D` | "créame un lienzo de 640×480, formato BGRX" |
| `ATTACH_BACKING` | "su memoria es esta: mi framebuffer, aquí" |
| `SET_SCANOUT` | "ese lienzo es lo que muestra el monitor 0" |
| `TRANSFER_TO_HOST_2D` | "te he cambiado estos píxeles: súbelos" |
| `RESOURCE_FLUSH` | "refresca la pantalla" |

Cada uno es una petición de bytes con cabecera `{type, flags, fence}`
y una respuesta (`RESP_OK_NODATA` o mejor). Dos descriptores: el
comando (lo lee el dispositivo) y la respuesta (la escribe). Es el
rendezvous del blk (cap. 10), sin sectores. El agente gpu habla con
QEMU *igual* que el VFS habla con el ext2: el protocolo de la pantalla
y el protocolo de los agentes convergieron hace años sin conocerse.

El dibujo en sí es prosa: el driver pinta en su propio framebuffer
(memoria contigua de `alloc_dma`) y, cuando quiere que se vea, lo
anuncia con el par transfer + flush. El formato elegido tiene su
pequeño placer de ingeniería: en `B8G8R8X8`, los bytes en memoria son
B,G,R,X — así que un `u32` little-endian `0x00RRGGBB` cae exactamente
donde debe. El color "natural" de los humanos sale gratis en ARM.

## 35.2 El dialecto, heredado

virtio-gpu es *modern-only* en la especificación, como el teclado del
cap. 34 — y como él, el QEMU real lo expone por transporte legacy sin
pedir perdón. El init bilingüe del capítulo pasado se copió tal cual y
funcionó a la primera: la lección se pagó una vez y ya rinde
intereses. (Con `-display none`, además, `GET_DISPLAY_INFO` contesta
que no hay scanout *habilitado* — el driver cae a 640×480 por defecto
y QEMU lo acepta sin pestañear: la pantalla existe aunque nadie la
mire, como los árboles del bosque.)

## 35.3 draw(1): la bandera por mensajes

```mermaid
sequenceDiagram
    participant D as draw (musl)
    participant G as agente gpu
    participant Q as QEMU
    D->>G: GPU_INFO → 640×480
    loop cada rectángulo
        D->>G: GPU_RECT {x,y,w,h,0xRRGGBB}
        G->>G: fill() en el framebuffer (aún invisible)
    end
    D->>G: GPU_FLUSH
    G->>Q: TRANSFER_TO_HOST_2D + RESOURCE_FLUSH
    Q-->>Q: la K aparece en el scanout
```

`draw` pinta la bandera de K OS: fondo casi negro, una **K de
rectángulos color óxido** (0xb3400f — el kernel está escrito en Rust,
el homenaje era obligatorio), y tres franjas RGB de calibración. Cada
rectángulo es un mensaje; el flush final presenta todo de golpe. Esa
separación — dibujar barato muchas veces, presentar caro una vez — es
la misma lección del caché de bloques del cap. 21, con colores.

Dos detalles del protocolo `GPU_RECT` merecen lupa. Primero: `x,y,w,h`
viajan en `data[0], data[2], data[3], data[4]` — **saltándose
data[1]**, que es la longitud del payload inline. La trampa que cobró
tres veces (caps. 11, 15, 29) ya se esquiva por reflejo: el capítulo
en que no caes en la trampa es el capítulo en que la trampa se volvió
doctrina. Segundo: quien habla con el gpu es un binario musl con las
syscalls nativas, como `actors` y `keys` — tercer capítulo seguido, y
ya es costumbre de la casa.

## 35.4 Pruébalo (sin ventana)

```sh
K$ draw
pintado 640x480: la K esta en pantalla
```

¿Y cómo *ves* la pantalla de una máquina sin monitor? Con el monitor
de QEMU (Ctrl-A c):

```
(qemu) screendump /tmp/kos.ppm
```

Eso vuelca el scanout a un PPM aunque corras con `-display none` — la
verificación de este capítulo fue exactamente esa: seis píxeles de
control comprobados a mano sobre el volcado (fondo, marco, la K, las
tres franjas), los seis exactos al byte. Si corres QEMU con `-display
cocoa` en su lugar, la K te mira desde una ventana de verdad.

El inventario del kernel, por tercera vez: un sondeo del device id 16
y una línea de manifiesto. El resto — el protocolo de comandos, el
framebuffer, la política de presentación — son 300 líneas en EL0. Una
pantalla entera sin tocar EL1: el cap. 36 cerrará la temporada con el
sistema de archivos que ya era de actores antes de que existieran los
nuestros.
