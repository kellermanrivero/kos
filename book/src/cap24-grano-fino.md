# Capítulo 24 — Grano fino: desmontar el candado... y medir

La última línea de la lista nueva pedía dos cosas: sustituir el candado
gigante por locks de grano fino, **y medir cuánto importa**. Este
capítulo hace ambas — y la medición resulta ser la mitad más
instructiva, porque no dice lo que esperábamos que dijera.

## 24.1 Qué se puede soltar, y por qué

Desmontar un candado gigante no va de echar valor: va de encontrar
razones de PROPIEDAD por las que cada acceso es seguro sin él. Dos
carriles salen del BKL:

- **Syscalls puras** (getpid, gettid, los stubs que asienten,
  mem_info): tocan registros del frame y el `CURRENT` de este core —
  que solo escribe este core. Nada compartido, cero locks. El trap las
  despacha y vuelve sin pasar por el candado (ni por la entrega de
  señales: el siguiente tick, que es camino lento, se ocupa — 10 ms de
  retraso máximo, confesado).
- **El fault COW** (cap. 12), el carril estrella: corre bajo un nuevo
  **lock de memoria por agente** en vez del BKL. El argumento de
  propiedad, que es el corazón del capítulo: el agente está Running en
  ESTE core, así que nadie muta su `Agent` (las señales letales se
  difieren para los Running — cap. 19 — y la tumba exige Dead); su
  espacio de direcciones solo puede tocarlo desde fuera un `gcopy`
  ajeno — y gcopy ahora toma ese mismo lock, en orden por id cuando son
  dos, con la jerarquía pactada: BKL → mm → SHARED → FRAMES. El carril
  rápido entra por mm sin BKL y jamás lo toma después: sin ciclos, sin
  inversiones.

## 24.2 La medición: el null-syscall benchmark

`syscalls` martillea `getpid()` — la syscall que no hace nada, el
metro-patrón de los kernels desde los 80 — y las tuberías del cap. 13
lo paralelizan. Primero, lo que el grano fino SÍ compró:

```text
getpid, un solo core:
  con candado gigante:   1046 ns/syscall
  carril rápido:          924 ns/syscall     (−12%: el CAS y sus barreras)
```

Y ahora, la gráfica que nos bajó los humos:

```text
getpid en paralelo (carril rápido, SIN candado nuestro):
  ×1:  924 ns      ×2: 3048 ns      ×3: 6859 ns      ×4: 6850 ns
  ... y con el candado gigante puesto, ×4: 7038 ns. Casi lo mismo.
```

## 24.3 El cuello estaba en otro castillo

Quitamos nuestro candado y el paralelo no mejoró. ¿Cómo? Porque el
banco de pruebas es QEMU en modo TCG, y en TCG **cada excepción
emulada pasa por la maquinaria global del emulador** — QEMU tiene,
irónicamente, su propio candado gigante (el BQL, *Big QEMU Lock*, y la
contabilidad de bloques de traducción). `spin` escalaba perfecto en el
cap. 19 porque es cómputo puro de usuario; `getpid` 200.000 veces es
200.000 excepciones, y esas serializan en el ANFITRIÓN, no en K OS. La
prueba está en la curva: la degradación 924→3048→6859 ocurre igual con
nuestro candado desmontado — el techo no es nuestro.

Esta es, posiblemente, la lección más valiosa del libro entero, y por
eso cierra la serie: **mide, y prepárate para que la medición te
corrija**. La optimización era correcta (el −12% sin contención es
real, y los argumentos de propiedad valen en hardware de verdad, donde
el carril COW paralelo sí tendría su oportunidad); pero ESTE banco no
puede demostrar su beneficio paralelo, y decir otra cosa sería
maquillaje. El rendimiento no se hereda de los diagramas: se mide a
través de cada capa — y a veces la capa lenta es una que no es tuya.

Queda dicho para el lector con una placa ARM real sobre la mesa: K OS
arranca en cualquier virt-like con PSCI; la curva de `syscalls | ...`
en silicio de verdad es el experimento que este capítulo le deja
preparado.

## 24.4 Pruébalo

```sh
K$ syscalls
syscalls: 200000 getpid en 184 ms (924 ns/syscall, core 1)
K$ syscalls | syscalls | syscalls | syscalls     ← la curva de la humildad
K$ cow                                           ← ahora cronometrado
cow: el fork costo 13 marcos; escribir 256 paginas costo 256 (2480 us)
```

En `kernel/src/trap/mod.rs`, `FINE_GRAINED: bool` apaga el carril
rápido: así se midió el "antes", y así puedes repetir el experimento
entero — que es, al final, lo único que este capítulo de verdad enseña.
