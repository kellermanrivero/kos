/* wc: contar lineas, palabras y bytes de stdin.
 * El companero clasico de una tuberia: `ls /bin | wc`. */
#include <stdio.h>
#include <unistd.h>

int main(void) {
    char buf[256];
    long lines = 0, words = 0, bytes = 0;
    int inword = 0, n;
    while ((n = read(0, buf, sizeof buf)) > 0) {
        bytes += n;
        for (int i = 0; i < n; i++) {
            char c = buf[i];
            if (c == '\n') lines++;
            if (c == ' ' || c == '\t' || c == '\n')
                inword = 0;
            else if (!inword) {
                inword = 1;
                words++;
            }
        }
    }
    printf("%7ld %7ld %7ld\n", lines, words, bytes);
    return 0;
}
