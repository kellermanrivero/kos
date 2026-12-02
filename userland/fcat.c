/* Prueba del capitulo 8: leer archivos y teclado a traves del VFS. */
#include <stdio.h>
#include <string.h>
#include <fcntl.h>
#include <unistd.h>
#include <dirent.h>

int main(void) {
    /* 1. cat /etc/motd */
    int fd = open("/etc/motd", O_RDONLY);
    if (fd < 0) { printf("open motd fallo\n"); return 1; }
    char buf[256]; int n;
    printf("--- /etc/motd ---\n");
    while ((n = read(fd, buf, sizeof buf)) > 0) fwrite(buf, 1, n, stdout);
    close(fd);

    /* 2. ls / */
    printf("--- ls / ---\n");
    DIR *d = opendir("/");
    struct dirent *e;
    while (d && (e = readdir(d))) printf("  %s%s\n", e->d_name,
        e->d_type == DT_DIR ? "/" : "");
    if (d) closedir(d);

    /* 3. eco de una linea del teclado */
    printf("escribe algo: ");
    fflush(stdout);
    n = read(0, buf, sizeof buf - 1);
    if (n > 0) { buf[n] = 0; printf("dijiste: %s", buf); }
    return 0;
}
