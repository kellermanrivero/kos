/* dns: resolver un nombre de verdad, con paquetes de verdad (cap. 17).
 *
 *   dns example.com
 *
 * Construye una consulta DNS, se la manda por UDP al resolver de QEMU
 * (10.0.2.3:53) a traves del agente net, y parsea la respuesta. Todo el
 * viaje: musl -> syscalls nativas -> mensajes -> virtio-net -> slirp ->
 * el DNS real de tu maquina -> Internet. La carga util viaja por grants.
 *
 * Sin timeout: si la red no contesta, Ctrl-C (cap. 14) te rescata. */
#include <stdio.h>
#include <string.h>
#include <unistd.h>

#define KOS_SEND   0x1001
#define KOS_RECV   0x1002
#define KOS_GRANT  0x1050
#define KOS_REVOKE 0x1051
#define NET_AGENT  8

#define NET_UDP_SEND   0x90
#define NET_UDP_RECV   0x92

struct kmsg {
    unsigned from, tag;
    unsigned long long corr;
    unsigned long long data[6];
};

static int net_rpc(struct kmsg *m) {
    if (syscall(KOS_SEND, NET_AGENT, m) < 0) return -1;
    return syscall(KOS_RECV, NET_AGENT, m) < 0 ? -1 : 0;
}

int main(int argc, char **argv) {
    if (argc < 2) {
        printf("uso: dns <nombre>\n");
        return 1;
    }
    const char *name = argv[1];

    /* La consulta: cabecera + QNAME en etiquetas + tipo A, clase IN. */
    unsigned char q[300];
    memset(q, 0, sizeof q);
    q[0] = 0x4b; q[1] = 0x4f;      /* id: "KO" */
    q[2] = 0x01;                   /* RD: recursion, por favor */
    q[5] = 0x01;                   /* qdcount = 1 */
    int o = 12;
    const char *p = name;
    while (*p) {
        const char *dot = strchr(p, '.');
        int l = dot ? (int)(dot - p) : (int)strlen(p);
        if (l < 1 || l > 63 || o + l + 2 > 280) { printf("dns: nombre invalido\n"); return 1; }
        q[o++] = l;
        memcpy(q + o, p, l);
        o += l;
        p += l + (dot ? 1 : 0);
    }
    q[o++] = 0;
    q[o++] = 0; q[o++] = 1;        /* tipo A */
    q[o++] = 0; q[o++] = 1;        /* clase IN */

    /* Enviar: la carga va por un grant de solo lectura al agente net. */
    long gq = syscall(KOS_GRANT, NET_AGENT, (long)q, o, 0);
    if (gq < 0) { printf("dns: sin grants\n"); return 1; }
    struct kmsg m = { 0 };
    m.tag = NET_UDP_SEND;
    m.data[0] = 0x0a000203;                 /* 10.0.2.3 */
    m.data[1] = (53u << 16) | 7777;         /* 53 <- 7777 */
    m.data[2] = o;
    m.data[3] = gq;
    if (net_rpc(&m) < 0 || (long long)m.data[0] < 0) {
        printf("dns: no pude enviar (%lld)\n", (long long)m.data[0]);
        return 1;
    }
    syscall(KOS_REVOKE, gq);

    /* Esperar la respuesta en el puerto 7777, con un grant de escritura. */
    unsigned char r[512];
    long gr = syscall(KOS_GRANT, NET_AGENT, (long)r, sizeof r, 1);
    memset(&m, 0, sizeof m);
    m.tag = NET_UDP_RECV;
    m.data[0] = 7777;
    m.data[1] = gr;
    m.data[2] = sizeof r;
    if (net_rpc(&m) < 0 || (long long)m.data[0] < 0) {
        printf("dns: sin respuesta\n");
        return 1;
    }
    syscall(KOS_REVOKE, gr);
    int n = (int)m.data[0];

    /* Parsear: saltar cabecera y pregunta; leer los registros A. */
    if (n < 12 || r[0] != 0x4b || r[1] != 0x4f) { printf("dns: respuesta rara\n"); return 1; }
    int ancount = (r[6] << 8) | r[7];
    o = 12;
    while (o < n && r[o]) o += r[o] + 1;    /* la pregunta, de vuelta */
    o += 5;
    int found = 0;
    for (int a = 0; a < ancount && o + 12 <= n; a++) {
        if (r[o] & 0xc0) {                  /* nombre comprimido: 2 bytes */
            o += 2;
        } else {                            /* etiquetas hasta el 0 */
            while (o < n && r[o]) o += r[o] + 1;
            o++;
        }
        int type = (r[o] << 8) | r[o + 1];
        int rdlen = (r[o + 8] << 8) | r[o + 9];
        o += 10;
        if (type == 1 && rdlen == 4 && o + 4 <= n) {
            printf("dns: %s -> %d.%d.%d.%d\n", name, r[o], r[o + 1], r[o + 2], r[o + 3]);
            found = 1;
        }
        o += rdlen;
    }
    if (!found)
        printf("dns: %s no tiene registros A (ancount=%d)\n", name, ancount);
    return !found;
}
