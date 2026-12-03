/* sigdemo: atrapar SIGINT en pleno calculo (cap. 14).
 *
 * Instala un handler, se pone a quemar CPU, y cuando pulsas Ctrl-C el
 * kernel congela el computo, ejecuta el handler, y el sigreturn vuelve
 * EXACTAMENTE a la instruccion interrumpida. Dos senales y se despide. */
#include <signal.h>
#include <stdio.h>
#include <unistd.h>

static volatile sig_atomic_t hits = 0;

static void on_int(int sig) {
    (void)sig;
    hits++;
    static const char msg[] = "\n[sigdemo] SIGINT atrapado en pleno calculo!\n";
    write(1, msg, sizeof msg - 1);
}

int main(void) {
    struct sigaction sa = { 0 };
    sa.sa_handler = on_int;
    sigaction(SIGINT, &sa, 0);

    printf("sigdemo: calculando; Ctrl-C para interrumpir (2 veces = salir)\n");
    unsigned long i = 0;
    while (hits < 2) {
        if (++i % 20000000ul == 0) write(1, ".", 1);
    }
    printf("\nsigdemo: dos senales bastan; salgo civilizadamente\n");
    return 0;
}
