/* mount: la tabla de montajes del VFS (cap. 29).
 *
 *   mount                  lista los montajes
 *   mount <agente> <pref>  monta el FS del agente en /<pref>
 *   mount -u <pref>        desmonta
 */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#define KOS_SEND 0x1001
#define KOS_RECV 0x1002
#define VFS 2
#define T_MOUNTS    0xa2
#define T_MOUNT_ADD 0xa4
#define T_UMOUNT    0xa6

struct kmsg {
    unsigned from, tag;
    unsigned long long corr;
    unsigned long long data[6];
};

static void put_bytes(struct kmsg *m, const char *s, int len) {
    unsigned char buf[32] = { 0 };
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

static int vfs_rpc(struct kmsg *m) {
    if (syscall(KOS_SEND, VFS, m) < 0) return -1;
    return syscall(KOS_RECV, VFS, m) < 0 ? -1 : 0;
}

int main(int argc, char **argv) {
    struct kmsg m = { 0 };

    if (argc == 1) {
        printf("%-10s %8s %s\n", "prefijo", "agente", "estado");
        for (int n = 0;; n++) {
            memset(&m, 0, sizeof m);
            m.tag = T_MOUNTS;
            m.data[0] = n;
            if (vfs_rpc(&m) < 0) { printf("mount: sin VFS\n"); return 1; }
            char name[33];
            if (get_bytes(&m, name) == 0) break;
            printf("/%-9s %8llu %s\n", name, m.data[0] & 0xffffffffu,
                   (m.data[0] >> 32) ? "vivo" : "sin respuesta");
        }
        return 0;
    }
    if (argc == 3 && !strcmp(argv[1], "-u")) {
        m.tag = T_UMOUNT;
        put_bytes(&m, argv[2], strlen(argv[2]));
        if (vfs_rpc(&m) < 0 || (long long)m.data[0] < 0) {
            printf("mount: no pude desmontar %s\n", argv[2]);
            return 1;
        }
        printf("desmontado /%s\n", argv[2]);
        return 0;
    }
    if (argc == 3) {
        m.tag = T_MOUNT_ADD;
        m.data[0] = atoi(argv[1]);
        put_bytes(&m, argv[2], strlen(argv[2]));
        if (vfs_rpc(&m) < 0 || (long long)m.data[0] < 0) {
            printf("mount: fallo (%lld)\n", (long long)m.data[0]);
            return 1;
        }
        printf("agente %s montado en /%s\n", argv[1], argv[2]);
        return 0;
    }
    printf("uso: mount | mount <agente> <prefijo> | mount -u <prefijo>\n");
    return 1;
}
