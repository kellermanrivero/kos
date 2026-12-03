/* cow: demostrar que fork() ya es copy-on-write (cap. 12).
 *
 * Dos preguntas, con numeros:
 *   1. ¿Cuantos marcos fisicos cuesta un fork?   (deberian ser pocos:
 *      tablas de paginas y pila de kernel, no el 1 MB del buffer)
 *   2. ¿Cuantos cuesta ESCRIBIR tras el fork?    (una pagina por fault)
 * Y la de siempre: ¿el padre conserva sus datos aunque el hijo escriba?
 *
 * mem_info (syscall nativa 0x1030) devuelve los marcos libres del kernel. */
#include <stdio.h>
#include <string.h>
#include <unistd.h>
#include <sys/wait.h>

#define KOS_MEM_INFO 0x1030
#define NPAG 256 /* 1 MB */

static char buf[NPAG * 4096];

static long marcos(void) { return syscall(KOS_MEM_INFO); }

int main(void) {
    /* Tocar todo el buffer ANTES del fork: que las paginas existan ya. */
    memset(buf, 'A', sizeof buf);

    long antes = marcos();
    pid_t pid = fork();
    if (pid == 0) {
        long tras_fork = marcos();
        for (int i = 0; i < NPAG; i++)
            buf[i * 4096] = 'B'; /* una escritura por pagina: NPAG faults */
        long tras_escribir = marcos();
        printf("cow: el fork costo %ld marcos; escribir %d paginas costo %ld\n",
               antes - tras_fork, NPAG, tras_fork - tras_escribir);
        fflush(stdout); /* _exit no vacia los buffers de stdio */
        _exit(0);
    }
    waitpid(pid, 0, 0);

    for (int i = 0; i < (int)sizeof buf; i++)
        if (buf[i] != 'A') {
            printf("cow: FALLO — el hijo pintarrajeo la memoria del padre\n");
            return 1;
        }
    printf("cow: la memoria del padre esta intacta (1 MB de 'A')\n");
    return 0;
}
