/* eintr: una syscall bloqueante interrumpida por una senal (cap. 20).
 *
 * Instala un handler de SIGINT (SIN SA_RESTART) y se bloquea leyendo el
 * teclado. El Ctrl-C debe: (1) ejecutar el handler, (2) hacer que read()
 * devuelva -1 con errno=EINTR, y (3) NO dejar fantasmas — la siguiente
 * linea tecleada es del shell, no de un read muerto. */
#include <signal.h>
#include <stdio.h>
#include <errno.h>
#include <string.h>
#include <unistd.h>

static void on_int(int sig) {
    (void)sig;
    static const char m[] = "\n[eintr] handler ejecutado en mitad del read\n";
    write(2, m, sizeof m - 1);
}

int main(void) {
    struct sigaction sa = { 0 };
    sa.sa_handler = on_int; /* sa_flags = 0: queremos VER el EINTR */
    sigaction(SIGINT, &sa, 0);

    printf("eintr: bloqueado leyendo el teclado; pulsa Ctrl-C\n");
    char buf[64];
    int n = read(0, buf, sizeof buf);
    if (n < 0 && errno == EINTR) {
        printf("eintr: read() devolvio -1 con errno=EINTR — la senal gano\n");
        return 0;
    }
    printf("eintr: read devolvio %d\n", n);
    return 1;
}
