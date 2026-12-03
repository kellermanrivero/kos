/* rm: borrar archivos (cap. 26). Sin -r: los directorios son sagrados. */
#include <stdio.h>
#include <unistd.h>

int main(int argc, char **argv) {
    if (argc < 2) {
        printf("uso: rm <archivo>...\n");
        return 1;
    }
    int rc = 0;
    for (int i = 1; i < argc; i++)
        if (unlink(argv[i]) < 0) {
            printf("rm: no pude borrar %s\n", argv[i]);
            rc = 1;
        }
    return rc;
}
