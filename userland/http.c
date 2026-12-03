/* http: descargar una pagina web DE VERDAD (cap. 22).
 *
 *   http example.com [/ruta]
 *
 * Resuelve el nombre por DNS (UDP, cap. 17), abre un TCP al puerto 80
 * (handshake de tres vias en el agente net), manda un GET HTTP/1.0 y
 * vuelca la respuesta hasta el FIN del servidor. Un binario musl que no
 * conoce sockets: todo viaja en mensajes y grants. */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#define KOS_SEND   0x1001
#define KOS_RECV   0x1002
#define KOS_GRANT  0x1050
#define KOS_REVOKE 0x1051
#define NET_AGENT  8

#define NET_UDP_SEND 0x90
#define NET_UDP_RECV 0x92
#define TCP_CONNECT  0x96
#define TCP_SEND     0x98
#define TCP_RECV     0x9c
#define TCP_CLOSE    0x9e

struct kmsg {
    unsigned from, tag;
    unsigned long long corr;
    unsigned long long data[6];
};

static int net_rpc(struct kmsg *m) {
    if (syscall(KOS_SEND, NET_AGENT, m) < 0) return -1;
    return syscall(KOS_RECV, NET_AGENT, m) < 0 ? -1 : 0;
}

/* Resuelve `name` a una IPv4 (u32 estilo 0x0A000203) o 0. */
static unsigned resolve(const char *name) {
    unsigned char q[300];
    memset(q, 0, sizeof q);
    q[0] = 0x4b; q[1] = 0x4f; q[2] = 0x01; q[5] = 0x01;
    int o = 12;
    const char *p = name;
    while (*p) {
        const char *dot = strchr(p, '.');
        int l = dot ? (int)(dot - p) : (int)strlen(p);
        if (l < 1 || l > 63 || o + l + 2 > 280) return 0;
        q[o++] = l;
        memcpy(q + o, p, l);
        o += l;
        p += l + (dot ? 1 : 0);
    }
    q[o++] = 0; q[o++] = 0; q[o++] = 1; q[o++] = 0; q[o++] = 1;

    long gq = syscall(KOS_GRANT, NET_AGENT, (long)q, o, 0);
    struct kmsg m = { 0 };
    m.tag = NET_UDP_SEND;
    m.data[0] = 0x0a000203;
    m.data[1] = (53u << 16) | 7778;
    m.data[2] = o;
    m.data[3] = gq;
    if (gq < 0 || net_rpc(&m) < 0 || (long long)m.data[0] < 0) return 0;
    syscall(KOS_REVOKE, gq);

    unsigned char r[512];
    long gr = syscall(KOS_GRANT, NET_AGENT, (long)r, sizeof r, 1);
    memset(&m, 0, sizeof m);
    m.tag = NET_UDP_RECV;
    m.data[0] = 7778;
    m.data[1] = gr;
    m.data[2] = sizeof r;
    if (gr < 0 || net_rpc(&m) < 0 || (long long)m.data[0] < 0) return 0;
    syscall(KOS_REVOKE, gr);
    int n = (int)m.data[0];
    if (n < 12) return 0;
    int an = (r[6] << 8) | r[7];
    o = 12;
    while (o < n && r[o]) o += r[o] + 1;
    o += 5;
    for (int a = 0; a < an && o + 12 <= n; a++) {
        if (r[o] & 0xc0) o += 2;
        else { while (o < n && r[o]) o += r[o] + 1; o++; }
        int type = (r[o] << 8) | r[o + 1];
        int rdlen = (r[o + 8] << 8) | r[o + 9];
        o += 10;
        if (type == 1 && rdlen == 4)
            return ((unsigned)r[o] << 24) | (r[o+1] << 16) | (r[o+2] << 8) | r[o+3];
        o += rdlen;
    }
    return 0;
}

int main(int argc, char **argv) {
    struct kmsg m = { 0 };
    if (argc < 2) {
        printf("uso: http <nombre> [/ruta]\n");
        return 1;
    }
    const char *host = argv[1];
    const char *path = argc > 2 ? argv[2] : "/";

    /* http <host> <ruta> <n>: simulador de red mala — pierde 1 de cada n
     * segmentos salientes y deja que el RTO los resucite (cap. 27). */
    if (argc > 3) {
        memset(&m, 0, sizeof m);
        m.tag = 0xa0; /* NET_LOSS */
        m.data[0] = (unsigned)atoi(argv[3]);
        net_rpc(&m);
        fprintf(stderr, "http: red mala activada (1 de cada %s se pierde)\n", argv[3]);
    }

    unsigned ip = resolve(host);
    if (!ip) {
        printf("http: no pude resolver %s\n", host);
        return 1;
    }
    fprintf(stderr, "http: %s -> %u.%u.%u.%u, conectando al 80...\n",
            host, ip >> 24, (ip >> 16) & 255, (ip >> 8) & 255, ip & 255);

    memset(&m, 0, sizeof m);
    m.tag = TCP_CONNECT;
    m.data[0] = ip;
    m.data[1] = 80;
    if (net_rpc(&m) < 0 || (long long)m.data[0] < 0) {
        printf("http: conexion rechazada (%lld)\n", (long long)m.data[0]);
        return 1;
    }

    char req[256];
    int rl = snprintf(req, sizeof req,
                      "GET %s HTTP/1.0\r\nHost: %s\r\nUser-Agent: KOS/1.0\r\n"
                      "Connection: close\r\n\r\n", path, host);
    long gs = syscall(KOS_GRANT, NET_AGENT, (long)req, rl, 0);
    memset(&m, 0, sizeof m);
    m.tag = TCP_SEND;
    m.data[0] = rl;
    m.data[1] = gs;
    if (gs < 0 || net_rpc(&m) < 0 || (long long)m.data[0] <= 0) {
        printf("http: no pude enviar la peticion\n");
        return 1;
    }
    syscall(KOS_REVOKE, gs);

    static char buf[2048];
    long gr = syscall(KOS_GRANT, NET_AGENT, (long)buf, sizeof buf, 1);
    long total = 0;
    for (;;) {
        memset(&m, 0, sizeof m);
        m.tag = TCP_RECV;
        m.data[0] = gr;
        m.data[1] = sizeof buf;
        if (net_rpc(&m) < 0 || (long long)m.data[0] < 0) break;
        int n = (int)m.data[0];
        if (n == 0) break; /* FIN: el servidor termino */
        write(1, buf, n);
        total += n;
    }
    syscall(KOS_REVOKE, gr);
    memset(&m, 0, sizeof m);
    m.tag = TCP_CLOSE;
    net_rpc(&m);
    fprintf(stderr, "\nhttp: %ld bytes recibidos\n", total);
    return 0;
}
