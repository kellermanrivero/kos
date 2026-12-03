/* mkdir: crear directorios (cap. 26). */
#include <stdio.h>
#include <sys/stat.h>

int main(int argc, char **argv) {
    if (argc < 2) {
        printf("uso: mkdir <dir>...\n");
        return 1;
    }
    int rc = 0;
    for (int i = 1; i < argc; i++)
        if (mkdir(argv[i], 0755) < 0) {
            printf("mkdir: no pude crear %s\n", argv[i]);
            rc = 1;
        }
    return rc;
}
