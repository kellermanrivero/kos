/* keys: espiar el teclado virtio-input desde el shell.
 *
 *   keys [n]    imprime n eventos EV_KEY (defecto 6) y sale
 *
 * Como actors(1), es un binario musl que usa las syscalls nativas de
 * K OS para hablar DIRECTAMENTE con el agente input (slot 14): un
 * proceso POSIX tambien es un agente. Ojo: estos eventos vienen del
 * teclado virtio (la ventana grafica de QEMU o su monitor con
 * `sendkey`), no de la consola serie por la que escribes. */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#define KOS_SEND 0x1001
#define KOS_RECV 0x1002
#define INPUT 14
#define INPUT_NEXT 0xb2

struct kmsg {
    unsigned from, tag;
    unsigned long long corr;
    unsigned long long data[6];
};

/* Nombres de los keycodes evdev que salen en las demos. */
static const char *keyname(unsigned code) {
    switch (code) {
    case 30: return "KEY_A"; case 48: return "KEY_B"; case 46: return "KEY_C";
    case 32: return "KEY_D"; case 18: return "KEY_E"; case 33: return "KEY_F";
    case 35: return "KEY_H"; case 37: return "KEY_K"; case 24: return "KEY_O";
    case 31: return "KEY_S"; case 57: return "KEY_SPACE"; case 28: return "KEY_ENTER";
    case 1:  return "KEY_ESC";
    default: return "KEY_?";
    }
}

int main(int argc, char **argv) {
    int want = argc > 1 ? atoi(argv[1]) : 6;
    printf("escuchando el teclado virtio (%d eventos EV_KEY)...\n", want);
    int seen = 0;
    while (seen < want) {
        struct kmsg m;
        memset(&m, 0, sizeof m);
        m.tag = INPUT_NEXT;
        if (syscall(KOS_SEND, INPUT, &m) < 0) {
            fprintf(stderr, "keys: no hay agente input\n");
            return 1;
        }
        if (syscall(KOS_RECV, INPUT, &m) < 0)
            return 1;
        unsigned type = m.data[0] >> 48;
        unsigned code = (m.data[0] >> 32) & 0xffff;
        unsigned value = m.data[0] & 0xffffffff;
        if (type != 1) /* EV_SYN y compañía: puntuacion, no texto */
            continue;
        printf("EV_KEY %-9s code=%-3u %s\n", keyname(code), code,
               value ? "pulsada" : "soltada");
        seen++;
    }
    return 0;
}
