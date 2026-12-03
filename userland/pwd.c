/* pwd: imprimir el directorio actual (que recuerda el VFS, cap. 16). */
#include <stdio.h>
#include <unistd.h>

int main(void) {
    char buf[64];
    if (!getcwd(buf, sizeof buf)) {
        printf("pwd: fallo\n");
        return 1;
    }
    puts(buf);
    return 0;
}
