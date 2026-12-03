# Capítulo 26 — rm y mkdir: nacer y morir en el árbol

El capítulo 21 enseñó a crear archivos y a escribirlos; faltaban los
otros dos verbos del ciclo de vida: borrar archivos y crear
directorios. Son más delicados de lo que parecen, porque ambos tocan
la estructura MÁS auditada de un ext2 — los directorios — y porque la
contabilidad por triplicado no perdona un campo.

## 26.1 unlink: borrar es fundir

Un directorio ext2 es una lista enlazada disfrazada: cada entrada dice
cuántos bytes ocupa (`rec_len`) y la siguiente empieza exactamente ahí.
Borrar NO es rellenar con ceros — es hacer que la entrada **anterior se
trague el hueco**: `prev.rec_len += victima.rec_len`. (Si la víctima
abría el bloque, se le pone inodo 0 y queda como hueco reutilizable.)
Después, la parte de inodos: un link menos; si era el último, los
bloques vuelven al bitmap (la maquinaria del truncado, reutilizada), el
inodo se vacía, se marca su `dtime`... y se devuelve a su bitmap con
sus dos contadores.

## 26.2 mkdir: cinco escrituras, cero perdón

Crear un directorio es el trámite más burocrático del sistema: (1) un
inodo 0755 con **2 links** — él mismo y su `.`; (2) su bloque inaugural
con `.` y `..` (12 bytes la primera; el resto del bloque, la segunda);
(3) el dirent en el padre, con ftype de directorio; (4) **un link más
al padre** — el `..` del hijo apunta hacia arriba y los links son
contabilidad de punteros, no de cariño; (5) el campo que nadie
recuerda: `bg_used_dirs_count`, el censo de directorios del grupo.
Olvida cualquiera de los cinco y e2fsck te lo recitará.

```sh
K$ mkdir /disk/obras
K$ echo primera > /disk/obras/a.txt
K$ rm /disk/obras/a.txt
K$ cd /disk/obras            ← un directorio de verdad, navegable
```

(`rmdir` queda fuera, confesado: exige verificar vacío y deshacer los
cinco trámites en orden inverso — el ejercicio se deja con el molde ya
a la vista.)

## 26.3 La cicatriz: p contra p+4, y el juez que la cazó

La primera versión del unlink pasó todas las pruebas de humo... y
e2fsck gritó: *"directory corrupted, offset 112"*. El volcado mostró un
`rec_len` de **33** — imposible: los rec_len son múltiplos de 4, y
ninguna suma de múltiplos de 4 da impar. Ese impar era la huella
dactilar del culpable: la fusión leía `u16le(line, p)` — **los 16 bits
bajos del INODO del predecesor** — en vez de `u16le(line, p + 4)`, su
rec_len. 33 = inodo 17 + rec 16. Un `+ 4` de distancia entre un
sistema de archivos y uno corrupto.

Dos moralejas, ambas de oro. La primera: la bisección ganó donde la
simulación mental fracasaba — un arranque por operación, fsck entre
medias, y el culpable (`rm`) quedó aislado en tres corridas. La
segunda: **el juez externo existe para los bugs que tus propias
pruebas no ven** — `ls` seguía mostrando cosas razonables sobre un
directorio ya podrido; solo el fsck, que recorre la estructura con la
desconfianza de treinta años, olió el cadáver. (Hubo segunda multa:
un `dtime` de 1 parece un puntero de la lista de huérfanos; las
partidas de defunción se firman con fechas de verdad.)

```text
$ e2fsck -fn target/disk.img      ← tras mkdir, creates, rm anidados
Pass 1..5 sin una queja.
```
