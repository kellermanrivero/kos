/* posix.c — el examen de la ventanilla POSIX completa (cap. 38).
 *
 * Recorre la API nueva de un tirón: fcntl de verdad, isatty honesto,
 * symlinks, rename, enlaces duros, ftruncate, pread/pwrite, O_APPEND y
 * nanosleep. Cada prueba imprime OK o FAIL con su errno: el veredicto
 * cabe en una pantalla. Se corre con un directorio de trabajo como
 * argumento: /host (9p) o /disk (ext2) — el mismo examen para ambos.
 */
#include <stdio.h>
#include <string.h>
#include <errno.h>
#include <fcntl.h>
#include <unistd.h>
#include <time.h>
#include <sys/stat.h>
#include <sys/utsname.h>

static int fails;

static void check(const char *name, int ok) {
    printf("%s %s", ok ? "OK  " : "FAIL", name);
    if (!ok) {
        printf(" (errno %d)", errno);
        fails++;
    }
    printf("\n");
}

static void path2(char *out, const char *dir, const char *f) {
    strcpy(out, dir);
    strcat(out, "/");
    strcat(out, f);
}

int main(int argc, char **argv) {
    const char *dir = argc > 1 ? argv[1] : "/host";
    char a[64], b[64], l[64];
    char buf[64];
    int fd, n;

    printf("== posix: examen en %s ==\n", dir);

    /* --- fcntl F_GETFL: la pregunta que mato a `ar` ------------------- */
    path2(a, dir, "px.txt");
    unlink(a);
    fd = open(a, O_RDWR | O_CREAT, 0644);
    check("open O_RDWR", fd >= 0);
    n = fcntl(fd, F_GETFL);
    check("fcntl F_GETFL es O_RDWR", (n & O_ACCMODE) == O_RDWR);

    /* --- isatty: solo la consola es una terminal ----------------------- */
    check("isatty(stdout)", isatty(1) == 1);
    check("!isatty(archivo)", isatty(fd) == 0);

    /* --- pwrite/pread: sin mover el cursor ----------------------------- */
    check("write", write(fd, "0123456789", 10) == 10);
    check("pwrite@4", pwrite(fd, "XY", 2, 4) == 2);
    check("pread@3", pread(fd, buf, 4, 3) == 4 && !memcmp(buf, "3XY6", 4));
    check("cursor quieto", lseek(fd, 0, SEEK_CUR) == 10);

    /* --- ftruncate: achicar y agrandar --------------------------------- */
    check("ftruncate(5)", ftruncate(fd, 5) == 0);
    struct stat st;
    check("fstat tras truncar", fstat(fd, &st) == 0 && st.st_size == 5);
    check("ftruncate(100)", ftruncate(fd, 100) == 0);
    check("el agujero lee ceros", pread(fd, buf, 4, 90) == 4 && !memcmp(buf, "\0\0\0\0", 4));
    close(fd);

    /* --- rename --------------------------------------------------------- */
    path2(b, dir, "px2.txt");
    unlink(b);
    check("rename", rename(a, b) == 0);
    check("el viejo no existe", open(a, O_RDONLY) < 0);
    fd = open(b, O_RDONLY);
    check("el nuevo responde", fd >= 0 && read(fd, buf, 5) == 5 && !memcmp(buf, "0123X", 5));
    close(fd);

    /* --- symlink / readlink / lstat ------------------------------------- */
    path2(l, dir, "px.lnk");
    unlink(l);
    check("symlink", symlink(b, l) == 0);
    n = readlink(l, buf, sizeof buf);
    check("readlink", n == (int)strlen(b) && !memcmp(buf, b, n));
    check("lstat ve el enlace", lstat(l, &st) == 0 && S_ISLNK(st.st_mode));
    check("stat ve el archivo", stat(l, &st) == 0 && S_ISREG(st.st_mode));
    fd = open(l, O_RDONLY);
    check("open sigue el enlace", fd >= 0 && read(fd, buf, 4) == 4 && !memcmp(buf, "0123", 4));
    close(fd);

    /* --- enlace duro ----------------------------------------------------- */
    path2(a, dir, "px.hard");
    unlink(a);
    check("link", link(b, a) == 0);
    fd = open(a, O_RDONLY);
    check("el duro responde", fd >= 0 && read(fd, buf, 4) == 4 && !memcmp(buf, "0123", 4));
    close(fd);

    /* --- O_APPEND -------------------------------------------------------- */
    fd = open(b, O_WRONLY | O_APPEND);
    check("open O_APPEND", fd >= 0);
    lseek(fd, 0, SEEK_SET); /* da igual: APPEND manda */
    check("append escribe al final", write(fd, "FIN", 3) == 3);
    close(fd);
    fd = open(b, O_RDONLY);
    check("append aterrizo al final",
          fd >= 0 && pread(fd, buf, 3, 100) == 3 && !memcmp(buf, "FIN", 3));
    close(fd);

    /* --- nanosleep: una siesta medida ------------------------------------ */
    struct timespec t0, t1, nap = { 0, 300 * 1000 * 1000 }; /* 300 ms */
    clock_gettime(CLOCK_MONOTONIC, &t0);
    check("nanosleep", nanosleep(&nap, 0) == 0);
    clock_gettime(CLOCK_MONOTONIC, &t1);
    long ms = (t1.tv_sec - t0.tv_sec) * 1000 + (t1.tv_nsec - t0.tv_nsec) / 1000000;
    check("durmio de verdad (>=250ms)", ms >= 250);

    /* --- uname ------------------------------------------------------------ */
    struct utsname u;
    check("uname", uname(&u) == 0 && !strcmp(u.machine, "aarch64"));

    /* limpieza */
    unlink(a);
    unlink(b);
    unlink(l);

    printf("== posix: %s ==\n", fails ? "HAY SUSPENSOS" : "todo aprobado");
    return fails ? 1 : 0;
}
