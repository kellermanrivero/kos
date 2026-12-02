/* sh: el shell minimo de K OS.
 *
 * Lee una linea, la parte en palabras, y o bien ejecuta un builtin
 * (exit, help) o hace el rito sagrado de UNIX: fork + execve + wait.
 * Busca los comandos en /bin si no llevan ruta. Sin pipes, sin
 * redirecciones, sin variables: el esqueleto del shell, para leerselo
 * entero en una sentada. */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <sys/wait.h>

#define MAXARGS 16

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

static void run(char **argv) {
    char path[96];
    if (argv[0][0] == '/')
        snprintf(path, sizeof path, "%s", argv[0]);
    else
        snprintf(path, sizeof path, "/bin/%s", argv[0]);

    if (access(path, F_OK) != 0) {
        printf("sh: no existe: %s\n", path);
        return;
    }
    pid_t pid = fork();
    if (pid == 0) {
        char *envp[] = { "PATH=/bin", "TERM=vt100", 0 };
        execve(path, argv, envp);
        printf("sh: no pude ejecutar %s\n", path);
        _exit(127);
    }
    if (pid < 0) {
        printf("sh: fork fallo\n");
        return;
    }
    int st = 0;
    waitpid(pid, &st, 0);
    if (WIFEXITED(st) && WEXITSTATUS(st) != 0)
        printf("sh: [%d] salio con %d\n", pid, WEXITSTATUS(st));
}

int main(void) {
    char line[256];
    char *argv[MAXARGS];

    printf("\nK OS sh — escribe 'help' si andas perdido\n");
    for (;;) {
        fputs("K$ ", stdout);
        fflush(stdout);
        if (!fgets(line, sizeof line, stdin)) break;

        int argc = tokenize(line, argv);
        if (argc == 0) continue;

        if (!strcmp(argv[0], "exit"))
            return argc > 1 ? atoi(argv[1]) : 0;
        if (!strcmp(argv[0], "help")) {
            printf("builtins: exit [n], help\n");
            printf("programas: ls, cat, echo, hello, fcat (en /bin)\n");
            continue;
        }
        run(argv);
    }
    return 0;
}
