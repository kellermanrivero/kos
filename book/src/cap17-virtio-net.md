# Capítulo 17 — virtio-net: K OS sale a Internet

El epílogo lo anunciaba con sorna: "el driver es primo hermano del blk;
encima, UDP". Hoy el primo llega — y al final del capítulo K OS le
pregunta a un servidor DNS **de verdad** por `example.com`, y el
servidor contesta. Un sistema operativo que resuelve nombres es un
sistema operativo que existe en el mundo.

## 17.1 Dos colas: el cartero entra y sale

La diferencia estructural con el disco (cap. 10) cabe en una frase: el
disco solo habla cuando se le pregunta; la red **te habla cuando
quiere**. Por eso virtio-net tiene dos virtqueues: la 1 transmite (como
el disco: descriptor, notify, used), pero la 0 **recibe**, y funciona al
revés — el driver publica de antemano 8 buffers vacíos, y el
dispositivo los va rellenando con las tramas que llegan. El trabajo del
driver es mantener el buzón surtido: consumir del anillo *used*,
procesar, y devolver el buffer al anillo *avail*.

```mermaid
flowchart LR
    subgraph NET["agente net"]
        TX["cola 1 (TX):<br/>trama lista → notify"]
        RX["cola 0 (RX):<br/>8 buffers vacíos publicados"]
    end
    Q["QEMU (slirp)"]
    TX -->|"used + IRQ"| Q
    Q -->|"rellena buffers<br/>used + IRQ"| RX
```

## 17.2 La pila de bolsillo: ARP, IPv4, UDP

Encima del cable, las tres capas mínimas, en ~150 líneas:

- **ARP**: antes de hablarle a una IP hay que saber su MAC. Una caché
  de DOS entradas basta — solo conocemos al gateway (10.0.2.2) y al DNS
  (10.0.2.3) de la red de usuario de QEMU. Y la cortesía inversa:
  cuando alguien pregunta "¿quién tiene 10.0.2.15?", contestamos.
- **IPv4**: cabecera de 20 bytes con el checksum de 1981 (RFC 1071:
  suma de a 16 bits con acarreo rotado — el algoritmo más longevo en
  producción del planeta).
- **UDP**: 8 bytes de cabecera y una decisión descarada: checksum 0,
  que en IPv4 significa legalmente "no lo calculé". La educación
  agradece los campos opcionales.

Sin DHCP (las direcciones de slirp son fijas y conocidas), sin TCP (el
ejercicio estrella que queda), sin fragmentación. El protocolo hacia
arriba es puro capítulo 15: `NET_UDP_SEND` y `NET_UDP_RECV` llevan la
orden en el mensaje y la carga por un **grant** — el agente net copia
el datagrama directamente entre el buffer DMA y la memoria del cliente.

## 17.3 La cicatriz: el wakeup perdido

La primera consulta DNS se colgó, y la autopsia es de libro de texto —
literalmente; esta cicatriz tiene nombre en todos los cursos de
concurrencia: **lost wakeup**. La secuencia: `tx()` envía el ARP y se
duerme esperando la notificación de "transmitido". Esa notificación
llega... fundida con la de "ha llegado un paquete" (las notificaciones
del kernel son bits que se funden con OR, cap. 6). `tx()` consume la
notificación, vuelve — y el bucle de ARP se duerme a esperar una
respuesta **que ya está en el anillo**, anunciada por una notificación
que ya nadie volverá a enviar. Deadlock.

La regla que lo cura es universal, de los semáforos de Dijkstra a los
condvars de POSIX: *con señales que se funden, comprueba el estado
ANTES de dormirte*. Todo bucle del agente net sondea el anillo RX antes
de cada `receive`. La versión de Erlang de la misma regla: un mensaje
puede llegar mientras haces otra cosa; procesa el buzón entero antes de
bloquearte.

## 17.4 dns: la demo que habla con el planeta

`dns` es un binario musl que no usa ni sockets (no los tenemos): habla
el protocolo de mensajes nativo, como `actors` en el cap. 11. Construye
la consulta DNS a mano — cabecera, nombre en etiquetas, tipo A — la
manda por grant al agente net, y aparca un RECV en el puerto 7777:

```mermaid
sequenceDiagram
    participant D as dns (musl)
    participant N as agente net
    participant S as slirp (QEMU)
    participant R as DNS real
    D->>N: NET_UDP_SEND {10.0.2.3:53, grant}
    N->>N: ARP → IPv4 → UDP
    N->>S: virtqueue TX
    S->>R: el datagrama, ya en tu red real
    R-->>S: respuesta DNS
    S-->>N: virtqueue RX + IRQ-como-mensaje
    N-->>D: NET_UDP_RECV_R {bytes} (gcopy al grant)
    D->>D: parsear registros A
```

## 17.5 Pruébalo

```sh
$ make run        # ahora con -netdev user y virtio-net-device
K$ dns example.com
dns: example.com -> 104.20.23.154
dns: example.com -> 172.66.147.243
K$ dns anthropic.com
dns: anthropic.com -> 160.79.104.10
```

Esas IPs no las inventó nadie de esta casa: salieron de tu resolver
real, contactado por un datagrama que nació en un binario musl, cruzó
el puente de mensajes, se vistió de ethernet en un agente de usuario,
y viajó por una virtqueue. Si no hay red, `dns` espera — y el Ctrl-C
del capítulo 14 te rescata: los capítulos ya se protegen entre ellos.
