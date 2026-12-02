/* init: el primer proceso POSIX. Muestra el motd, lanza el shell,
 * adopta huerfanos, y si el shell muere, lo resucita.
 * El clasico pid 1, en cuarenta lineas. */
#include <stdio.h>
#include <unistd.h>
#include <sys/wait.h>

static void motd(void) {
    FILE *f = fopen("/etc/motd", "r");
    if (!f) return;
    char buf[128];
    while (fgets(buf, sizeof buf, f)) fputs(buf, stdout);
    fclose(f);
}

int main(void) {
    printf("\ninit: userland de K OS arriba\n");
    motd();

    for (;;) {
        pid_t shell = fork();
        if (shell == 0) {
            char *argv[] = { "/bin/sh", 0 };
            char *envp[] = { "PATH=/bin", "TERM=vt100", 0 };
            execve("/bin/sh", argv, envp);
            _exit(127);
        }
        if (shell < 0) {
            printf("init: fork fallo\n");
            return 1;
        }
        /* Recoger a todo el mundo; si el finado es el shell, relanzar. */
        for (;;) {
            int st;
            pid_t dead = wait(&st);
            if (dead == shell) {
                printf("init: el shell salio (status %d); relanzando\n",
                       WEXITSTATUS(st));
                break;
            }
            if (dead < 0) break;
        }
    }
}
