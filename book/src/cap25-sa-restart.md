# Capítulo 25 — SA_RESTART: la syscall que se niega a morir

El capítulo 20 terminó con una confesión de una línea: "SA_RESTART se
ignora". Era la mitad que faltaba de la historia de EINTR — porque
POSIX da a cada handler la opción de elegir su filosofía: *entérate y
decide tú* (EINTR) o *entérate y sigue como si nada* (SA_RESTART). Un
sistema honesto ofrece las dos.

## 25.1 El truco: rebobinar el reloj cuatro bytes

¿Cómo "continúa" una syscall interrumpida? No se congela ni se
reanuda a medias — el truco de Linux, que copiamos con admiración, es
de una elegancia brutal: **se reejecuta desde cero**. En el momento de
entregar la señal, si la syscall acaba de devolver EINTR y el handler
pidió RESTART, el kernel hace dos retoques al contexto congelado:

```text
elr -= 4        ← el PC vuelve a apuntar AL svc (4 bytes exactos en ARM)
x0  = x0 original   ← el argumento que el valor de retorno había pisado
```

Y nada más. El handler corre, su `sigreturn` descongela el contexto
retocado... y la CPU, obediente, ejecuta el `svc` otra vez. El `read()`
renace completo, con sus argumentos intactos (x8 y x1-x7 nunca se
tocaron; solo x0 necesitaba rescate). La "continuación" es una mentira
piadosa: es un segundo intento indistinguible del primero.

## 25.2 Por qué aquí sale gratis

En un kernel cualquiera, reejecutar un `read()` interrumpido da miedo:
¿y si la petición vieja dejó rastro? Aquí no puede — la danza de
cancelación del capítulo 20 ya purgó los aparcados y drenó las réplicas
ANTES de que el EINTR llegara al proceso. El segundo `svc` parte de un
mundo limpio por construcción. Dos capítulos escritos por separado que
encajan sin una línea de pegamento: esa es la recompensa de los
protocolos bien cerrados.

El flag viaja en `sigaction` (sa_flags, bit 0x10000000) y se guarda
como un bitmask de 64 bits por agente — un bit por señal. Y hay un
detalle de musl que convierte la demo en lección: `signal()` instala
los handlers CON SA_RESTART; `sigaction` con sa_flags=0, sin él. Dos
programas gemelos, dos destinos:

```text
K$ eintr                 ← sigaction, sa_flags = 0
^C
eintr: read() devolvio -1 con errno=EINTR — la senal gano

K$ restart               ← signal(): SA_RESTART puesto por musl
^C
[restart] handler ejecutado... y el read sigue en pie
^C
[restart] handler ejecutado... y el read sigue en pie
hola mundo
restart: read sobrevivio a la senal y trajo 11 bytes: hola mundo
```

Dos señales, dos renacimientos del mismo `read`, y al final los bytes
llegan como si nada hubiera pasado. La tecla fue la misma; la política
la eligió el proceso. Exactamente como manda POSIX.
