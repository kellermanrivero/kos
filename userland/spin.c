/* spin: quemar CPU y contar cuanto tardo, y en que core (cap. 19).
 *
 * La demo de SMP: `spin | spin` lanza dos quemadores A LA VEZ (las dos
 * etapas de una tuberia viven en paralelo). Con un solo core tardarian
 * el doble; con varios, lo mismo que uno solo — y getcpu() delata que
 * corrieron en cores distintos. */
#include <stdio.h>
#include <time.h>
#include <unistd.h>

int main(void) {
    struct timespec t0, t1;
    clock_gettime(CLOCK_MONOTONIC, &t0);
    volatile unsigned long x = 0;
    for (unsigned long i = 0; i < 200000000ul; i++)
        x += i;
    clock_gettime(CLOCK_MONOTONIC, &t1);
    unsigned cpu = 0;
    syscall(168, &cpu, 0, 0); /* getcpu */
    long ms = (t1.tv_sec - t0.tv_sec) * 1000 + (t1.tv_nsec - t0.tv_nsec) / 1000000;
    /* A stderr: en `spin | spin`, el stdout de la primera etapa cae en
     * la tuberia y nadie lo lee; el fd 2 siempre es la consola. */
    fprintf(stderr, "spin: %ld ms en el core %u\n", ms, cpu);
    return 0;
}
