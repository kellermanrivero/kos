/* actors: hablar con el silo desde el shell.
 *
 *   actors list              censo de actores ligeros
 *   actors call <nombre> <n> invocar (y activar si hace falta)
 *
 * La gracia: este es un binario musl normal... que usa las syscalls
 * NATIVAS de K OS (send/receive, x8 >= 0x1000) via syscall(2). Un
 * proceso POSIX tambien es un agente, y puede hablar con los demas. */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#define KOS_SEND 0x1001
#define KOS_RECV 0x1002
#define SILO     7
#define SILO_CALL  0x50
#define SILO_LIST  0x52

struct kmsg {
    unsigned from, tag;
    unsigned long long corr;
    unsigned long long data[6];
};

static void put_bytes(struct kmsg *m, const char *s, int len) {
    unsigned char buf[32] = {0};
    if (len > 32) len = 32;
    memcpy(buf, s, len);
    m->data[1] = len;
    memcpy(&m->data[2], buf, 32);
}

static int get_bytes(struct kmsg *m, char *out) {
    int len = m->data[1] > 32 ? 32 : m->data[1];
    memcpy(out, &m->data[2], 32);
    out[len] = 0;
    return len;
}

static int silo_rpc(struct kmsg *m) {
    if (syscall(KOS_SEND, SILO, m) < 0) return -1;
    return syscall(KOS_RECV, SILO, m) < 0 ? -1 : 0;
}

int main(int argc, char **argv) {
    struct kmsg m = {0};

    if (argc >= 2 && !strcmp(argv[1], "list")) {
        printf("%-12s %8s %10s\n", "actor", "msgs", "reinicios");
        for (int n = 0; ; n++) {
            memset(&m, 0, sizeof m);
            m.tag = SILO_LIST;
            m.data[0] = n;
            if (silo_rpc(&m) < 0) { printf("actors: sin silo\n"); return 1; }
            char name[33];
            if (get_bytes(&m, name) == 0) break;
            printf("%-12s %8llu %10llu\n", name,
                   m.data[0] & 0xffffffffu, m.data[0] >> 32);
        }
        return 0;
    }

    if (argc >= 4 && !strcmp(argv[1], "call")) {
        m.tag = SILO_CALL;
        m.data[0] = strtoull(argv[3], 0, 10);
        put_bytes(&m, argv[2], strlen(argv[2]));
        if (silo_rpc(&m) < 0) { printf("actors: sin silo\n"); return 1; }
        if (m.data[1])
            printf("%s se estrello y fue REINICIADO por el supervisor\n", argv[2]);
        else
            printf("%s -> %llu\n", argv[2], m.data[0]);
        return 0;
    }

    printf("uso: actors list | actors call <nombre> <n>\n");
    printf("clases: echo-*  count-*  boom-* (explota cada 3a llamada)\n");
    return 1;
}
