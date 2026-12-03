/* draw: pintar en la pantalla virtio-gpu desde el shell.
 *
 * Dibuja la bandera de K OS: fondo oscuro, una K de rectangulos color
 * oxido (el kernel esta escrito en Rust), y las tres franjas RGB de
 * rigor para calibrar. Cada rectangulo es UN mensaje al agente gpu;
 * el flush final lo presenta todo de golpe.
 *
 * Verificacion sin ventana: en el monitor de QEMU (Ctrl-A c),
 *   screendump /tmp/kos.ppm                                  */
#include <stdio.h>
#include <string.h>
#include <unistd.h>

#define KOS_SEND 0x1001
#define KOS_RECV 0x1002
#define GPU 15
#define GPU_INFO 0xb4
#define GPU_RECT 0xb6
#define GPU_FLUSH 0xb8

struct kmsg {
    unsigned from, tag;
    unsigned long long corr;
    unsigned long long data[6];
};

static int rpc(struct kmsg *m) {
    if (syscall(KOS_SEND, GPU, m) < 0) return -1;
    return syscall(KOS_RECV, GPU, m) < 0 ? -1 : 0;
}

/* ojo: data[1] es la longitud inline — x,y viajan en data[0]/data[2] */
static void rect(unsigned x, unsigned y, unsigned w, unsigned h, unsigned rgb) {
    struct kmsg m;
    memset(&m, 0, sizeof m);
    m.tag = GPU_RECT;
    m.data[0] = x; m.data[2] = y; m.data[3] = w; m.data[4] = h; m.data[5] = rgb;
    rpc(&m);
}

int main(void) {
    struct kmsg m;
    memset(&m, 0, sizeof m);
    m.tag = GPU_INFO;
    if (rpc(&m) < 0) {
        fprintf(stderr, "draw: no hay agente gpu\n");
        return 1;
    }
    unsigned W = m.data[0], H = m.data[2];

    rect(0, 0, W, H, 0x101218);              /* fondo casi negro      */
    rect(20, 20, W - 40, H - 40, 0x1c2026);  /* marco interior        */

    /* La K, en rectangulos color oxido, centrada a ojo. */
    unsigned kx = W / 2 - 90, ky = H / 2 - 120, t = 36, kh = 240;
    rect(kx, ky, t, kh, 0xb3400f);                      /* asta       */
    for (unsigned i = 0; i < 6; i++) {                  /* brazo \    */
        rect(kx + t + i * 20, ky + 100 - (i + 1) * 18, 24, 22, 0xb3400f);
        rect(kx + t + i * 20, ky + 140 + i * 18, 24, 22, 0xb3400f); /* pierna / */
    }

    /* Franjas de calibracion, abajo. */
    unsigned bw = (W - 80) / 3;
    rect(40, H - 70, bw, 30, 0xff0000);
    rect(40 + bw, H - 70, bw, 30, 0x00ff00);
    rect(40 + 2 * bw, H - 70, bw, 30, 0x0000ff);

    memset(&m, 0, sizeof m);
    m.tag = GPU_FLUSH;
    if (rpc(&m) < 0 || (long long)m.data[0] < 0) {
        fprintf(stderr, "draw: flush fallo\n");
        return 1;
    }
    printf("pintado %ux%u: la K esta en pantalla\n", W, H);
    return 0;
}
