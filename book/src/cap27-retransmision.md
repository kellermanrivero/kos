# Capítulo 27 — Retransmisión: TCP se hace adulto

El capítulo 22 lo confesó en mayúsculas: sin temporizador de
retransmisión, nuestro TCP era un optimista irresponsable — funcionaba
porque entre K OS y slirp no se pierde nada. Hoy se paga EL ejercicio
de TCP: el RTO, la estimación de RTT, y la regla de Karn. Y de camino,
dos piezas de infraestructura que el resto del sistema hereda.

## 27.1 Dos regalos del kernel: el despertador y el reloj

Un protocolo con reintentos necesita saber la hora y pedir que lo
despierten. Hasta hoy, ningún agente podía hacer ninguna de las dos:

- **`timer_set(ms)`**: el despertador. A los `ms` milisegundos, el
  kernel enciende el bit 63 de notificaciones del llamador — la misma
  tubería que las IRQs (cap. 6): el tick de cualquier core revisa los
  plazos. Un vocabulario nuevo de UNA syscall.
- **El reloj de EL0**: `CNTKCTL_EL1` tiene dos bits que abren el
  contador genérico al espacio de usuario. Con ellos, `now_us()` es un
  `mrs` — los agentes miden microsegundos sin molestar al kernel.

Y la cicatriz conocida reaparece con uniforme nuevo: la notificación
del despertador puede tragársela una espera de transmisión (el wakeup
perdido del cap. 17), así que el bucle del net **comprueba y re-arma
la alarma antes de dormirse**. Tercera vez que la regla paga alquiler:
con señales que se funden, verifica el estado antes de dormir.

## 27.2 La maquinaria: snd_una, el búfer de reenvío y Karn

```mermaid
flowchart LR
    A["snd_una<br/>primer byte sin ACK"] --- B["sbuf: copia de<br/>[snd_una, snd_nxt)"] --- C["snd_nxt<br/>siguiente a enviar"]
    B -->|"RTO vence"| R["reenviar un MSS<br/>desde snd_una<br/>RTO ×2 (backoff)"]
    B -->|"llega ACK"| K["snd_una avanza<br/>muestra de RTT<br/>(si no hubo reenvío: Karn)"]
```

Cada byte enviado se guarda ANTES de transmitirse — si se pierde, de
ahí renace. El RTO sale de la receta de RFC 6298 en aritmética entera
(`SRTT`, `RTTVAR`, abrazaderas de 50 ms a 3 s), con su primera muestra
gratis: el propio apretón de manos. La **regla de Karn** es la sutileza
que separa a los adultos: jamás muestrees el RTT de un segmento
retransmitido — no sabes cuál de las dos copias generó el ACK, y un
RTT envenenado corrompe todos los que vienen. El SYN también reintenta
(con rendición al cuarto intento): conectar a una IP muerta por fin
devuelve ETIMEDOUT en vez de esperar la eternidad.

## 27.3 El simulador de red mala

¿Cómo se demuestra la retransmisión contra un slirp que no pierde
nada? Rompiendo la red nosotros: `NET_LOSS n` descarta deliberadamente
1 de cada n segmentos de datos SALIENTES. `http neverssl.com / 2` tira
el GET al vacío... y la página llega entera igualmente:

```text
[net] (segmento perdido a proposito)
[net] RTO: retransmitiendo datos
HTTP/1.1 200 OK
http: 4268 bytes recibidos        ← el mismo byte-exacto del cap. 22
```

## 27.4 La anécdota que validó el capítulo sola

Al probar la versión SIN pérdida inyectada, aparecieron tres
`reintentando el SYN` que nadie pidió. ¿Bug? Sospecha, bisección...
y entonces la prueba de control desde el anfitrión: `curl` contra el
mismo servidor **ni siquiera conectó en diez segundos** — la red del
laboratorio se había degradado en el puerto 80 en ese preciso momento.
Nuestro TCP, con sus reintentos de 500 ms, 1 s y 2 s, atravesó una red
genuinamente rota y trajo la página; el curl del anfitrión, no. No hay
mejor prueba de aceptación que la realidad portándose mal durante la
demo: la retransmisión no se probó contra un simulador — debutó en
producción.
