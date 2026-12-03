/* bench: medir el ancho de banda de read() (cap. 15).
 * Lee un archivo entero en trozos de 64 KB y reporta bytes, ms y KB/s.
 * La cifra interesante es el ANTES y el DESPUES de los grants. */
#include <stdio.h>
#include <stdlib.h>
#include <fcntl.h>
#include <unistd.h>
#include <time.h>

static char buf[65536];

int main(int argc, char **argv) {
    if (argc < 2) {
        printf("uso: bench <archivo> [trozo]\n");
        printf("  (trozo < 256 fuerza el camino viejo de 32 bytes)\n");
        return 1;
    }
    int chunk = argc > 2 ? atoi(argv[2]) : (int)sizeof buf;
    if (chunk < 1 || chunk > (int)sizeof buf) chunk = sizeof buf;
    int fd = open(argv[1], O_RDONLY);
    if (fd < 0) {
        printf("bench: no existe %s\n", argv[1]);
        return 1;
    }
    struct timespec t0, t1;
    clock_gettime(CLOCK_MONOTONIC, &t0);
    long total = 0;
    int n;
    while ((n = read(fd, buf, chunk)) > 0)
        total += n;
    clock_gettime(CLOCK_MONOTONIC, &t1);
    long ms = (t1.tv_sec - t0.tv_sec) * 1000 + (t1.tv_nsec - t0.tv_nsec) / 1000000;
    if (ms == 0) ms = 1;
    printf("bench: %ld bytes en %ld ms (%ld KB/s)\n", total, ms, total / ms * 1000 / 1024);
    close(fd);
    return 0;
}
