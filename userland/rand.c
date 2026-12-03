/* rand: entropía de verdad vía getrandom(2).
 *
 * Cada línea recorre: musl -> svc 278 -> puente -> mensaje RNG_GET ->
 * agente rng -> virtqueue -> QEMU -> /dev/urandom del Mac -> vuelta.
 * Dos ejecuciones iguales = bug; distintas = capítulo pagado. */
#include <stdio.h>
#include <stdlib.h>
#include <sys/random.h>

int main(int argc, char **argv) {
    int lines = argc > 1 ? atoi(argv[1]) : 2;
    unsigned char buf[32];
    for (int l = 0; l < lines; l++) {
        ssize_t n = getrandom(buf, sizeof buf, 0);
        if (n < 0) {
            perror("getrandom");
            return 1;
        }
        for (ssize_t i = 0; i < n; i++)
            printf("%02x", buf[i]);
        printf("\n");
    }
    return 0;
}
