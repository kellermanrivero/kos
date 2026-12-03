/* actors: hablar con el silo desde el shell.
 *
 *   actors list                censo (estado, mensajes, reinicios)
 *   actors call <nombre> <n>   invocar (y activar si hace falta)
 *   actors link <a> <b>        enlazar: si uno cae, caen los dos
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
static int SILO = 7;   /* cambiable con @N al final de la orden */
static int MANUAL = 0; /* @N presente: saltarse el directorio */
#define GDIR 12
#define DIR_LOOKUP 0xa8
#define DIR_LIST   0xac
#define SILO_CALL  0x50
#define SILO_LIST  0x52
#define SILO_LINK  0x54
#define SILO_MON   0x56
#define SILO_CAST  0x58
#define SILO_MIG   0x5a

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

static int rpc(int dst, struct kmsg *m) {
    if (syscall(KOS_SEND, dst, m) < 0) return -1;
    return syscall(KOS_RECV, dst, m) < 0 ? -1 : 0;
}

static int silo_rpc(struct kmsg *m) { return rpc(SILO, m); }

/* Sin @N: preguntar al directorio donde vive (y colocarlo si es nuevo).
 * hint: silo preferido si no existe (0 = que decida el hash). */
static void dir_route(const char *name, int hint) {
    if (MANUAL) return;
    struct kmsg d = { 0 };
    d.tag = DIR_LOOKUP;
    d.data[0] = hint;
    put_bytes(&d, name, strlen(name));
    if (rpc(GDIR, &d) == 0 && (long long)d.data[0] > 0)
        SILO = (int)d.data[0];
}

int main(int argc, char **argv) {
    struct kmsg m = {0};

    /* "@11" como ultimo argumento: hablar con ese silo. */
    if (argc >= 2 && argv[argc - 1][0] == '@') {
        SILO = atoi(argv[argc - 1] + 1);
        MANUAL = 1;
        argv[--argc] = 0;
    }

    if (argc >= 2 && !strcmp(argv[1], "dirs")) {
        printf("%-12s %s\n", "actor", "silo");
        for (int n = 0;; n++) {
            memset(&m, 0, sizeof m);
            m.tag = DIR_LIST;
            m.data[0] = n;
            if (rpc(GDIR, &m) < 0) { printf("actors: sin directorio\n"); return 1; }
            char name[33];
            if (get_bytes(&m, name) == 0) break;
            printf("%-12s %llu\n", name, m.data[0]);
        }
        return 0;
    }

    if (argc >= 2 && !strcmp(argv[1], "list")) {
        static const char *status[] = { "activo", "dormido", "abandonado" };
        printf("%-12s %-10s %6s %9s %7s\n", "actor", "estado", "msgs", "reinicios", "eventos");
        for (int n = 0; ; n++) {
            memset(&m, 0, sizeof m);
            m.tag = SILO_LIST;
            m.data[0] = n;
            if (silo_rpc(&m) < 0) { printf("actors: sin silo\n"); return 1; }
            char name[33];
            if (get_bytes(&m, name) == 0) break;
            unsigned st = m.data[0] >> 60;
            printf("%-12s %-10s %6llu %9llu %7llu\n", name,
                   status[st > 2 ? 2 : st],
                   m.data[0] & 0xffffffffu,
                   (m.data[0] >> 32) & 0xffffu,
                   (m.data[0] >> 48) & 0xfffu);
        }
        return 0;
    }

    if (argc >= 4 && !strcmp(argv[1], "call")) {
        dir_route(argv[2], 0);
        m.tag = SILO_CALL;
        m.data[0] = strtoull(argv[3], 0, 10);
        put_bytes(&m, argv[2], strlen(argv[2]));
        if (silo_rpc(&m) < 0) { printf("actors: sin silo\n"); return 1; }
        if (m.data[1] == 2)
            printf("%s esta ABANDONADO: el supervisor se rindio con el\n", argv[2]);
        else if (m.data[1] == 1)
            printf("%s se estrello y fue REINICIADO por el supervisor\n", argv[2]);
        else
            printf("%s -> %llu\n", argv[2], m.data[0]);
        return 0;
    }

    if (argc >= 4 && !strcmp(argv[1], "migrate")) {
        dir_route(argv[2], 0); /* el origen lo dice el directorio */
        m.tag = SILO_MIG;
        m.data[0] = atoi(argv[3]);
        put_bytes(&m, argv[2], strlen(argv[2]));
        if (silo_rpc(&m) < 0) { printf("actors: sin silo\n"); return 1; }
        if ((long long)m.data[0] < 0)
            printf("actors: la mudanza fallo (%lld)\n", (long long)m.data[0]);
        else
            printf("%s emigro al silo %s con su estado a cuestas\n", argv[2], argv[3]);
        return 0;
    }

    if (argc >= 4 && !strcmp(argv[1], "cast")) {
        dir_route(argv[2], 0);
        m.tag = SILO_CAST;
        m.data[0] = strtoull(argv[3], 0, 10);
        put_bytes(&m, argv[2], strlen(argv[2]));
        if (silo_rpc(&m) < 0) { printf("actors: sin silo\n"); return 1; }
        if ((long long)m.data[0] < 0)
            printf("actors: buzon lleno o silo sin sitio\n");
        else
            printf("mensaje encolado en el buzon de %s\n", argv[2]);
        return 0;
    }

    if (argc >= 4 && (!strcmp(argv[1], "link") || !strcmp(argv[1], "monitor"))) {
        int mon = argv[1][0] == 'm';
        dir_route(argv[2], 0);       /* a: donde viva (o donde caiga) */
        dir_route(argv[3], SILO);    /* b: colocalizado con a si es nuevo */
        char pair[32];
        snprintf(pair, sizeof pair, "%s %s", argv[2], argv[3]);
        m.tag = mon ? SILO_MON : SILO_LINK;
        put_bytes(&m, pair, strlen(pair));
        if (silo_rpc(&m) < 0) { printf("actors: sin silo\n"); return 1; }
        if ((long long)m.data[0] < 0)
            printf("actors: fallo (%lld)\n", (long long)m.data[0]);
        else if (mon)
            printf("%s vigila a %s (monitor: se entera sin morir)\n", argv[2], argv[3]);
        else
            printf("%s y %s comparten destino (link)\n", argv[2], argv[3]);
        return 0;
    }

    printf("uso: actors list|dirs|call|cast|link|monitor|migrate ... [@silo]\n");
    printf("     sin @silo, el directorio de grains decide (cap. 31)\n");
    printf("     cast ping-X N: peloteo asincrono ping/pong por buzones\n");
    printf("clases: echo-*  count-*  boom-* (explota cada 3a llamada)\n");
    return 1;
}
