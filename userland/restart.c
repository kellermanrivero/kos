/* restart: SA_RESTART en accion (cap. 25).
 *
 * El gemelo de eintr.c, con UNA diferencia: el handler se instala con
 * signal(), que en musl pone SA_RESTART. El Ctrl-C ejecuta el handler...
 * y el read() SIGUE ESPERANDO como si nada: el kernel rebobino el svc. */
#include <signal.h>
#include <stdio.h>
#include <unistd.h>

static void on_int(int sig) {
    (void)sig;
    static const char m[] =
        "\n[restart] handler ejecutado... y el read sigue en pie\n";
    write(2, m, sizeof m - 1);
}

int main(void) {
    signal(SIGINT, on_int); /* signal() = sigaction con SA_RESTART */
    printf("restart: leyendo; Ctrl-C NO me interrumpe. Teclea algo para salir\n");
    char buf[64];
    int n = read(0, buf, sizeof buf);
    if (n > 0)
        printf("restart: read sobrevivio a la senal y trajo %d bytes: %.*s", n, n, buf);
    else
        printf("restart: read devolvio %d (no deberia)\n", n);
    return n <= 0;
}
