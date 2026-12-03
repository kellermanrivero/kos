# Capítulo 22 — TCP: el apretón de manos con el mundo

El capítulo 17 dejó a K OS hablando UDP — postales al vacío, sin acuse
de recibo. La "lista nueva" del epílogo reservaba el ejercicio estrella:
TCP. Hoy el agente net gana un TCP cliente y, al final del capítulo, un
Apache de verdad le responde `HTTP/1.1 200 OK` a un binario musl que no
sabe lo que es un socket.

## 22.1 Lo que TCP es de verdad

Despojado de treinta años de optimizaciones, TCP son cuatro ideas:

1. **Números de secuencia**: cada byte tiene un número; SYN y FIN
   también consumen uno (el detalle que todo implementador olvida una
   vez y nunca más).
2. **El apretón de tres manos**: SYN → SYN/ACK → ACK, con el que ambos
   lados acuerdan sus números iniciales.
3. **ACKs acumulativos**: "he recibido todo hasta aquí". Un segmento
   fuera de orden no se guarda: se re-ACKea lo último bueno y el otro
   lado reenvía (nuestro atajo; un TCP adulto lo guardaría).
4. **La ventana**: cuánto sitio me queda — la nuestra es el hueco real
   del anillo de recepción de 8 KB, no un número de adorno.

El checksum trae su trampa histórica: es obligatorio (adiós al truco
del UDP) y se calcula con una **pseudo-cabecera** — las IPs y el
protocolo se suman aunque no viajen en el segmento. Es la capa 4
fisgoneando la capa 3, pecado original de 1981 que rompe toda
estratificación limpia... y detecta paquetes entregados al host
equivocado. Ingeniería contra pureza: ganó la ingeniería.

## 22.2 El estado: una conexión, tres estados

```mermaid
stateDiagram-v2
    direction LR
    CERRADO --> SYN_SENT : TCP_CONNECT<br/>(SYN; el cliente se aparca)
    SYN_SENT --> ESTABLECIDO : SYN/ACK → ACK<br/>(se despierta al aparcado)
    ESTABLECIDO --> ESTABLECIDO : datos ⇄ ACKs
    ESTABLECIDO --> CERRADO : FIN del otro (RECV→0)<br/>o TCP_CLOSE (FIN y adiós)
    SYN_SENT --> CERRADO : RST
```

La implementación es deliberadamente mínima: UNA conexión, cliente
solo, y **sin retransmisión** — entre K OS y slirp no se pierde un
paquete, y el temporizador de retransmisión (con su estimación de RTT,
Karn, Nagle y compañía) es EL ejercicio con el que TCP se vuelve
adulto. Confesado en mayúsculas. Lo que sí está completo: el handshake,
la contabilidad de secuencias, el checksum con pseudo-cabecera, el
remontaje en orden en un ring, FIN y RST.

El patrón de servicio es el de la casa: `TCP_CONNECT` **aparca** al
cliente hasta que llegue el SYN/ACK (el tty del cap. 8, las tuberías
del 13, los RECV del 17 — a estas alturas, aparcar es el verbo más
usado del sistema); los datos viajan por grants; `TCP_RECV` entrega del
anillo o se aparca; el FIN del servidor se convierte en el 0 de
fin-de-archivo que todo programa UNIX entiende.

## 22.3 La prueba: un Apache al otro lado

`http` hace el viaje completo — DNS por UDP (cap. 17), TCP al 80, un
`GET` HTTP/1.0, y volcar hasta el FIN:

```text
K$ http neverssl.com
http: neverssl.com -> 34.223.124.45, conectando al 80...
HTTP/1.1 200 OK
Date: Thu, 03 Dec 2026 08:12:29 GMT
Server: Apache/2.4.68 ()
Content-Length: 3961
Content-Type: text/html; charset=UTF-8
...
http: 4268 bytes recibidos
```

Las cuentas cierran con precisión de notario: 3961 de cuerpo más 307 de
cabeceras son exactamente los 4268 que cruzaron — en tres o cuatro
segmentos que llegaron, se remontaron en orden, se ACKearon y acabaron
en `write(1)`. Del handshake al FIN, cada byte pasó por: musl →
syscalls nativas → mensajes → grants → agente net → virtqueue → slirp
→ un servidor Apache en Oregón. Catorce capítulos de maquinaria, y
ninguno sobró.

(Anécdota de bitácora: la primera prueba contra `example.com` devolvió
la página de "contenido bloqueado" del proveedor de red local. K OS
habló TCP tan correctamente que hasta la censura del ISP le llegó
entera y bien formada.)
