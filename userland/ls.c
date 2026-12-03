/* ls: listar directorios. */
#include <stdio.h>
#include <dirent.h>

static int ls(const char *path) {
    DIR *d = opendir(path);
    if (!d) {
        printf("ls: no pude abrir %s\n", path);
        return 1;
    }
    struct dirent *e;
    while ((e = readdir(d)))
        printf("%s%s\n", e->d_name, e->d_type == DT_DIR ? "/" : "");
    closedir(d);
    return 0;
}

int main(int argc, char **argv) {
    if (argc < 2) return ls("."); /* el directorio actual (cap. 16) */
    int rc = 0;
    for (int i = 1; i < argc; i++) {
        if (argc > 2) printf("%s:\n", argv[i]);
        rc |= ls(argv[i]);
    }
    return rc;
}
