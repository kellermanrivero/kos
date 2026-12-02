/* El primer programa POSIX de K OS: musl estático, sin modificar.
 * Si esto imprime, el camino entero funciona:
 * printf → musl → svc (Linux ABI) → puente del kernel → mensaje al VFS
 * → mensaje al tty → MMIO del PL011 → tu terminal. */
#include <stdio.h>

int main(int argc, char **argv) {
    printf("hola desde %s: un binario musl corriendo sobre agentes\n",
           argc > 0 ? argv[0] : "?");
    fprintf(stderr, "stderr tambien funciona\n");
    return 0;
}
