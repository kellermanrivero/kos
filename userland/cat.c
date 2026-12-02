/* cat: concatenar archivos (o stdin) en stdout. */
#include <stdio.h>
#include <fcntl.h>
#include <unistd.h>

static int dump(int fd) {
    char buf[512];
    int n;
    while ((n = read(fd, buf, sizeof buf)) > 0)
        if (write(1, buf, n) != n) return 1;
    return n < 0;
}

int main(int argc, char **argv) {
    if (argc < 2) return dump(0);
    int rc = 0;
    for (int i = 1; i < argc; i++) {
        int fd = open(argv[i], O_RDONLY);
        if (fd < 0) {
            printf("cat: no existe: %s\n", argv[i]);
            rc = 1;
            continue;
        }
        rc |= dump(fd);
        close(fd);
    }
    return rc;
}
