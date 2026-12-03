# Capítulo 18 — El silo adulto: ciclo de vida, links y rendición

El capítulo 11 dejó el silo en su infancia: activación virtual y un
supervisor de un solo truco. La sección 11.5 era la lista de lo que un
silo adulto añadiría — y este capítulo la recorre: desactivación con
almacén de estado, links al estilo Erlang, y la estrategia de
supervisión que nadie nombra en las charlas: rendirse.

## 18.1 La desactivación: el actor es eterno, su activación no

La idea más contraintuitiva de Orleans es que **la activación es un
detalle de implementación**. El actor `count-a` existe siempre,
conceptualmente; que ocupe RAM ahora mismo es asunto del runtime. El
silo lo toma al pie de la letra: solo caben **4 actores activos**. Al
activar el quinto, el más ocioso (reloj LRU) se desactiva — su estado
pasa al almacén — y la próxima invocación lo resucita con su memoria
intacta:

```text
K$ actors call count-a 10
count-a -> 10
   ... cuatro actores más tarde: count-a es desactivado ...
K$ actors call count-a 5
[silo] actor reactivado: recuerda su estado
count-a -> 15                ← 10 + 5: el almacén no olvida
```

Ese `15` es el capítulo entero en un número. El cliente no supo nunca
si `count-a` estaba materializado o dormido; la identidad sobrevive a
la activación. (El almacén es la propia RAM del silo — un Orleans de
verdad lo escribiría en un storage externo; confesado.)

```mermaid
stateDiagram-v2
    direction LR
    [*] --> Activo : primera invocación<br/>(activación virtual)
    Activo --> Dormido : LRU al llenarse el silo<br/>(estado → almacén)
    Dormido --> Activo : invocación<br/>(estado ← almacén)
    Activo --> Abandonado : 3er reinicio<br/>(el supervisor se rinde)
    Dormido --> Abandonado : arrastrado por un link
```

## 18.2 Links: *let it crash* es una política de grupo

En Erlang, `link/1` declara que dos procesos **comparten destino**: si
uno muere, el otro recibe la señal de salida y, por defecto, muere
también. Parece cruel y es lo contrario: si B no puede funcionar sin A,
que B siga vivo tras la muerte de A es un estado corrupto andante.
Mejor que caigan juntos y renazcan juntos, limpios.

```text
K$ actors link boom-x count-b
K$ actors call boom-x 1    (×3: la tercera explota)
[silo] actor estrellado; reiniciado
[silo] link: la caida arrastra al actor enlazado
```

`count-b` no hizo nada — y perdió su estado igualmente, con su contador
de reinicios incrementado. Su delito: haber declarado dependencia. La
propagación aquí es de un salto (sin cascadas transitivas) y los
`monitor` de Erlang — enterarse sin morir — quedan de ejercicio: son
los links sin la parte dramática.

## 18.3 La rendición: la estrategia de supervisión olvidada

Un supervisor que reinicia PARA SIEMPRE a un actor roto no es
resiliencia: es un bucle de crash con buena prensa. Los supervisores de
Erlang llevan límites (`max_restarts` por ventana de tiempo) y, al
superarlos, **escalan**: matan todo su subárbol y dejan el problema al
supervisor de arriba. El silo implementa la versión de una sola planta:
al tercer reinicio, el actor queda **abandonado** — sus invocaciones
devuelven un error honesto en vez de otra reencarnación inútil.

```text
K$ actors call boom-x 1        ← novena invocación, tercer crash
[silo] demasiados reinicios: actor ABANDONADO por el supervisor
K$ actors list
actor        estado         msgs  reinicios
count-b      abandonado        2          3   ← arrastrado por el link
boom-x       abandonado        9          3
```

## 18.4 La pregunta de investigación, revisitada

El epílogo plantó una pregunta: *¿puede un driver ser un actor ligero
supervisado?* Con el silo adulto ya se puede razonar en serio. Un
driver ES un bucle `receive → estado → responder` (los capítulos 8 y 17
lo demuestran), así que encajaría. Lo que falta no es el modelo — son
tres capacidades del runtime: que el silo pueda poseer recursos de
kernel EN NOMBRE de sus actores (¿de quién es la IRQ si el actor que la
pidió está desactivado?), rutas de mensajes hacia actores ligeros
(hoy solo el silo tiene buzón de verdad), y un almacén que sobreviva al
silo mismo. Ninguna es imposible; las tres son espacio de usuario. La
pregunta queda abierta — pero ya es una pregunta de ingeniería, no de
fe.

## 18.5 Pruébalo

```sh
$ make run
K$ actors call count-a 10
K$ actors call count-b 1     # ...hasta count-e: mira la desactivación
K$ actors call count-a 5     # → 15: el almacén recuerda
K$ actors link boom-x count-b
K$ actors call boom-x 1      # ×3 → el link arrastra a count-b
K$ actors call boom-x 1      # ×6 más → ABANDONADO
K$ actors list
```
