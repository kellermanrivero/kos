/* sh: el shell minimo de K OS.
 *
 * Lee una linea, la parte en palabras, y o bien ejecuta un builtin
 * (exit, help) o hace el rito sagrado de UNIX: fork + execve + wait.
 * Desde el cap. 13 tambien entiende tuberias: `ls /bin | cat` crea un
 * pipe, forkea las dos puntas y las conecta con dup2 — el fontanero
 * clasico, en veinte lineas. Busca los comandos en /bin si no llevan
 * ruta. Sin redirecciones a archivo (los FS son de solo lectura), sin
 * variables: el esqueleto del shell, para leerselo entero en una
 * sentada. */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <fcntl.h>
#include <sys/wait.h>
#include <signal.h>

#define MAXARGS 16
#define MAXSTAGES 4

static int tokenize(char *line, char **argv) {
    int argc = 0;
    char *p = strtok(line, " \t\n");
    while (p && argc < MAXARGS - 1) {
        argv[argc++] = p;
        p = strtok(0, " \t\n");
    }
    argv[argc] = 0;
    return argc;
}

/* Parte argv en etapas separadas por "|". Devuelve cuantas. */
static int split_pipeline(char **argv, char **stage[]) {
    int n = 0;
    stage[n++] = argv;
    for (int i = 0; argv[i]; i++) {
        if (!strcmp(argv[i], "|")) {
            argv[i] = 0; /* corta la etapa anterior */
            if (!argv[i + 1] || n == MAXSTAGES) return -1;
            stage[n++] = &argv[i + 1];
        }
    }
    return n;
}

static int resolve(char *cmd, char *path, size_t n) {
    if (cmd[0] == '/')
        snprintf(path, n, "%s", cmd);
    else
        snprintf(path, n, "/bin/%s", cmd);
    if (access(path, F_OK) != 0) {
        printf("sh: no existe: %s\n", path);
        return -1;
    }
    return 0;
}

static void run(char **argv) {
    char **stage[MAXSTAGES];
    int nstage = split_pipeline(argv, stage);
    if (nstage < 0) {
        printf("sh: tuberia mal formada\n");
        return;
    }

    /* Redireccion "... > archivo" en la ultima etapa (cap. 21). */
    char *outfile = 0;
    {
        char **last = stage[nstage - 1];
        int n = 0;
        while (last[n]) n++;
        if (n >= 2 && !strcmp(last[n - 2], ">")) {
            outfile = last[n - 1];
            last[n - 2] = 0;
        }
    }

    /* Comprobar todas las etapas antes de fontanear nada. */
    char path[MAXSTAGES][96];
    for (int s = 0; s < nstage; s++)
        if (resolve(stage[s][0], path[s], sizeof path[s]) < 0) return;

    int prevfd = -1; /* extremo de lectura de la tuberia anterior */
    int started = 0;
    for (int s = 0; s < nstage; s++) {
        int fds[2] = { -1, -1 };
        if (s < nstage - 1 && pipe(fds) < 0) {
            printf("sh: pipe fallo\n");
            break;
        }
        pid_t pid = fork();
        if (pid == 0) {
            /* El hijo: conectar stdin/stdout y soltar lo que sobra. */
            if (prevfd >= 0) { dup2(prevfd, 0); close(prevfd); }
            if (fds[1] >= 0) { dup2(fds[1], 1); close(fds[1]); close(fds[0]); }
            if (outfile && s == nstage - 1) {
                int ofd = open(outfile, O_WRONLY | O_CREAT | O_TRUNC, 0644);
                if (ofd < 0) {
                    printf("sh: no pude abrir %s para escribir\n", outfile);
                    _exit(1);
                }
                dup2(ofd, 1);
                close(ofd);
            }
            /* TMPDIR en el disco ext2 (cap. 40): tac y sort guardan ahí
             * sus archivos temporales — el ramfs no deja escribir. */
            char *envp[] = { "PATH=/bin", "TERM=vt100", "TMPDIR=/tmp", 0 };
            execve(path[s], stage[s], envp);
            printf("sh: no pude ejecutar %s\n", path[s]);
            _exit(127);
        }
        if (pid < 0) {
            printf("sh: fork fallo\n");
            if (fds[0] >= 0) { close(fds[0]); close(fds[1]); }
            break;
        }
        started++;
        /* El padre no usa la tuberia: cerrarla o jamas habria EOF. */
        if (prevfd >= 0) close(prevfd);
        if (fds[1] >= 0) close(fds[1]);
        prevfd = fds[0];
    }
    if (prevfd >= 0) close(prevfd);

    int st = 0, bad = 0;
    for (int s = 0; s < started; s++) {
        waitpid(-1, &st, 0);
        if (WIFEXITED(st) && WEXITSTATUS(st) != 0) bad = WEXITSTATUS(st);
    }
    if (bad)
        printf("sh: salio con %d\n", bad);
}

int main(int main_argc, char **main_argv) {
    char line[256];
    char *argv[MAXARGS];

    /* sh -c 'comando': el contrato que popen() y system() esperan de
     * cualquier /bin/sh (cap. 42). Una linea, el mismo rito, y salir
     * con el status pedido. El tribunal de libc-test exige ademas dos
     * minimos de civilizacion: `exit N` que de verdad devuelva N, y
     * `kill -9 $$` que de verdad se suicide ($$ = mi pid). */
    if (main_argc >= 3 && !strcmp(main_argv[1], "-c")) {
        char pidbuf[16];
        strncpy(line, main_argv[2], sizeof line - 1);
        line[sizeof line - 1] = 0;
        int argc = tokenize(line, argv);
        if (argc == 0) return 0;
        for (int i = 0; i < argc; i++)
            if (!strcmp(argv[i], "$$")) {
                snprintf(pidbuf, sizeof pidbuf, "%d", getpid());
                argv[i] = pidbuf;
            }
        if (!strcmp(argv[0], "exit"))
            return argc > 1 ? atoi(argv[1]) : 0;
        if (!strcmp(argv[0], "kill")) {
            int sig = 15, i = 1;
            if (argc > 2 && argv[1][0] == '-') { sig = atoi(argv[1] + 1); i = 2; }
            return kill(atoi(argv[i]), sig) ? 1 : 0;
        }
        run(argv);
        return 0;
    }

    printf("\nK OS sh — escribe 'help' si andas perdido\n");
    for (;;) {
        fputs("K$ ", stdout);
        fflush(stdout);
        if (!fgets(line, sizeof line, stdin)) break;

        int argc = tokenize(line, argv);
        if (argc == 0) continue;

        if (!strcmp(argv[0], "exit"))
            return argc > 1 ? atoi(argv[1]) : 0;
        if (!strcmp(argv[0], "cd")) {
            /* cd es builtin a la fuerza: un hijo cambiaria SU cwd y
             * moriria con el; el del shell debe cambiar aqui. */
            const char *dst = argc > 1 ? argv[1] : "/";
            if (chdir(dst) < 0)
                printf("cd: no existe (o no es directorio): %s\n", dst);
            continue;
        }
        if (!strcmp(argv[0], "help")) {
            printf("builtins: exit [n], cd [dir], help\n");
            printf("programas: ls, cat, echo, hello, cow, actors (en /bin)\n");
            printf("tuberias:  ls /bin | cat\n");
            continue;
        }
        run(argv);
    }
    return 0;
}
