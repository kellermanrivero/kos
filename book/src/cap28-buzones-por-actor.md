# Capítulo 28 — Buzones por actor: el silo completa su tesis

Desde el capítulo 11, el silo arrastraba una asimetría incómoda: sus
actores eran actores... a los que solo podía hablarles el mundo
exterior. Entre ellos, nada — ni buzones, ni envíos. La sección 11.5 lo
confesó ("mailboxes por actor") y el 23 pagó el precio: su DOWN
degeneró en un contador porque no había dónde dejar el mensaje. Hoy el
modelo de actores del silo se cierra: **cada actor tiene su buzón**.

## 28.1 cast: el verbo asíncrono

`call` (cap. 11) es síncrono: invocas y esperas el resultado. `cast` es
el verbo de Erlang (`gen_server:cast`): deja el mensaje en el buzón y
sigue con tu vida. El buzón es una colita acotada de 8 entradas por
actor; si se llena, el mensaje se pierde y se confiesa por la bitácora
(el backpressure fino es el ejercicio — y en Erlang de verdad, un
debate eterno).

La **bomba de buzones** (`silo_pump`) corre tras cada mensaje externo:
busca actores con correo, entrega de uno en uno, y repite hasta el
silencio — con presupuesto, porque un ciclo de casts no debe secuestrar
al silo. Es el planificador de los actores ligeros, en diez líneas.

## 28.2 Actores que se hablan: el peloteo

Con buzones, los actores por fin pueden responderse ENTRE ELLOS. Las
clases nuevas `ping-*`/`pong-*` se pasan el argumento restándole uno
por salto, cada mitad a través del buzón de la otra:

```text
K$ actors cast ping-a 6
mensaje encolado en el buzon de ping-a
K$ actors list
ping-a       activo          4   ← procesó 6, 4, 2, 0
pong-a       activo          3   ← procesó 5, 3, 1
```

Siete saltos asíncronos (6→0), repartidos 4/3 — la aritmética delata
el mecanismo. Y como los casts pasan por `behave()` con toda la
maquinaria de los caps. 18 y 23, un `cast` a `boom-*` también puede
estrellarse, ser supervisado, arrastrar links y persistir estado: los
dos verbos comparten un solo ciclo de vida.

## 28.3 DOWN se vuelve mensaje

La mejora silenciosa que justifica el capítulo: el aviso de monitor ya
no incrementa un contador por arte de magia — **encola un mensaje DOWN
en el buzón del vigía**, que la bomba entrega cuando le toca:

```text
K$ actors call boom-x 1      (×3: explota)
[silo] actor estrellado; reiniciado
[silo] DOWN entregado: el monitor proceso la noticia
K$ actors list
count-z      activo          0         0       1   ← eventos: DOWNs procesados
```

La diferencia parece cosmética y es doctrinal: en el modelo de
actores, *enterarse de algo* ES *recibir un mensaje* — no hay otra
forma de saber. El contador del cap. 23 era un atajo que saltaba por
encima de la tesis; el buzón la restituye. Con esto, el silo ejecuta
el modelo completo en miniatura: identidad virtual (11), desactivación
y almacén (18, 23), supervisión con links y monitores (18, 23), y
ahora mensajería entre pares. Lo que Erlang y Orleans hacen con
granjas, aquí cabe en un agente — que era, desde el capítulo 0, el
punto del libro.
