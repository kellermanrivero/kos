/* syscalls: el null-syscall benchmark de toda la vida (cap. 24).
 *
 * Martillea getpid() — la syscall que no hace nada — y reporta ns por
 * llamada. En paralelo (syscalls | syscalls | syscalls | syscalls) es
 * el detector de candados gigantes: si los cores se pisan en el kernel,
 * el numero se multiplica. */
#include <stdio.h>
#include <time.h>
#include <unistd.h>

#define N 200000

int main(void) {
    struct timespec t0, t1;
    clock_gettime(CLOCK_MONOTONIC, &t0);
    for (int i = 0; i < N; i++)
        getpid();
    clock_gettime(CLOCK_MONOTONIC, &t1);
    long ns = (t1.tv_sec - t0.tv_sec) * 1000000000L + (t1.tv_nsec - t0.tv_nsec);
    unsigned cpu = 0;
    syscall(168, &cpu, 0, 0);
    fprintf(stderr, "syscalls: %d getpid en %ld ms (%ld ns/syscall, core %u)\n",
            N, ns / 1000000, ns / N, cpu);
    return 0;
}
