//! El agente net: driver virtio-net + una pila UDP/IP de bolsillo.
//!
//! Primo hermano del blk (cap. 10): mismo transporte virtio-mmio legacy,
//! pero con DOS colas — la 0 recibe (el driver publica buffers vacíos y
//! el dispositivo los rellena), la 1 transmite. Encima del cable viven
//! las tres capas mínimas para hablar con el mundo de QEMU (slirp):
//! ARP (¿qué MAC tiene esta IP?), IPv4 (con su checksum de 1981) y UDP
//! (cuyo checksum es, legalmente, opcional — y esta casa lo aprovecha).
//!
//! La red de usuario de QEMU regala direcciones fijas: nosotros somos
//! 10.0.2.15, el gateway 10.0.2.2 y el DNS 10.0.2.3. Sin DHCP: educación
//! antes que burocracia.
//!
//! Protocolo hacia arriba: NET_UDP_SEND / NET_UDP_RECV, con la carga
//! viajando por grants (cap. 15) — los mensajes solo llevan la orden.

#![no_std]
#![no_main]

use core::sync::atomic::{fence, Ordering};
use kos_abi::{tag, user, Message, ANY, FROM_KERNEL, TAG_NOTIFY};

const MMIO: u64 = 0x2000_0000;
const DMA_VA: u64 = 0x3000_0000;
const QSIZE: usize = 8;

const OUR_IP: u32 = 0x0a00_020f; // 10.0.2.15
const GW_IP: u32 = 0x0a00_0202; // 10.0.2.2
const DNS_IP: u32 = 0x0a00_0203; // 10.0.2.3

// Registros virtio-mmio (legacy).
const MAGIC: u64 = 0x00;
const VERSION: u64 = 0x04;
const DEVICE_ID: u64 = 0x08;
const GUEST_FEATURES: u64 = 0x20;
const GUEST_PAGE_SIZE: u64 = 0x28;
const QUEUE_SEL: u64 = 0x30;
const QUEUE_NUM: u64 = 0x38;
const QUEUE_ALIGN: u64 = 0x3c;
const QUEUE_PFN: u64 = 0x40;
const QUEUE_NOTIFY: u64 = 0x50;
const INT_STATUS: u64 = 0x60;
const INT_ACK: u64 = 0x64;
const STATUS: u64 = 0x70;
const CONFIG: u64 = 0x100; // los 6 primeros bytes: nuestra MAC

const ST_ACK: u32 = 1;
const ST_DRIVER: u32 = 2;
const ST_DRIVER_OK: u32 = 4;

// Región DMA (10 páginas):
//   anillo RX @ 0 · anillo TX @ 8192 · 8 buffers RX de 2 KB @ 16384 ·
//   1 buffer TX @ 32768. Cada buffer: [cabecera virtio-net 10 B][trama].
const RX_RING: u64 = 0;
const TX_RING: u64 = 8192;
const RX_BUFS: u64 = 16384;
const TX_BUF: u64 = 32768;
const BUF_SZ: u64 = 2048;
const VNET_HDR: usize = 10;

static mut REG_BASE: u64 = MMIO;

fn reg_read(off: u64) -> u32 {
    unsafe { core::ptr::read_volatile((REG_BASE + off) as *const u32) }
}
fn reg_write(off: u64, v: u32) {
    unsafe { core::ptr::write_volatile((REG_BASE + off) as *mut u32, v) }
}
fn dma_write<T>(off: u64, v: T) {
    unsafe { core::ptr::write_volatile((DMA_VA + off) as *mut T, v) }
}
fn dma_read<T: Copy>(off: u64) -> T {
    unsafe { core::ptr::read_volatile((DMA_VA + off) as *const T) }
}
fn buf_slice(off: u64, len: usize) -> &'static mut [u8] {
    unsafe { core::slice::from_raw_parts_mut((DMA_VA + off) as *mut u8, len) }
}

// ------------------------------------------------------- el driver ------

struct Net {
    dma_pa: u64,
    irq: u32,
    mac: [u8; 6],
    rx_avail: u16,
    rx_used: u16,
    tx_avail: u16,
    tx_used: u16,
}

/// Escribe un descriptor en el anillo `ring` (RX_RING o TX_RING).
fn desc(ring: u64, i: u64, addr: u64, len: u32, flags: u16) {
    let base = ring + i * 16;
    dma_write::<u64>(base, addr);
    dma_write::<u32>(base + 8, len);
    dma_write::<u16>(base + 12, flags);
    dma_write::<u16>(base + 14, 0);
}

impl Net {
    fn init(mmio_pa: u64, irq: u32) -> Net {
        user::map_phys(mmio_pa & !0xfff, MMIO, 0x1000);
        unsafe { REG_BASE = MMIO + (mmio_pa & 0xfff) };
        assert!(reg_read(MAGIC) == 0x7472_6976, "no es virtio");
        assert!(reg_read(DEVICE_ID) == 1, "no es una tarjeta de red");
        assert!(reg_read(VERSION) == 1, "transporte no-legacy");

        let dma_pa = user::alloc_dma(DMA_VA, 10 * 4096);
        assert!(dma_pa > 0, "sin memoria DMA");
        let dma_pa = dma_pa as u64;

        reg_write(STATUS, 0);
        reg_write(STATUS, ST_ACK);
        reg_write(STATUS, ST_ACK | ST_DRIVER);
        reg_write(GUEST_FEATURES, 0); // sin lujos: cabecera de 10 bytes
        reg_write(GUEST_PAGE_SIZE, 4096);

        reg_write(QUEUE_SEL, 0); // RX
        reg_write(QUEUE_NUM, QSIZE as u32);
        reg_write(QUEUE_ALIGN, 4096);
        reg_write(QUEUE_PFN, ((dma_pa + RX_RING) >> 12) as u32);

        reg_write(QUEUE_SEL, 1); // TX
        reg_write(QUEUE_NUM, QSIZE as u32);
        reg_write(QUEUE_ALIGN, 4096);
        reg_write(QUEUE_PFN, ((dma_pa + TX_RING) >> 12) as u32);

        reg_write(STATUS, ST_ACK | ST_DRIVER | ST_DRIVER_OK);

        let mut mac = [0u8; 6];
        for (i, b) in mac.iter_mut().enumerate() {
            *b = unsafe {
                core::ptr::read_volatile((REG_BASE + CONFIG + i as u64) as *const u8)
            };
        }

        let mut net =
            Net { dma_pa, irq, mac, rx_avail: 0, rx_used: 0, tx_avail: 0, tx_used: 0 };
        // Publicar los 8 buffers de recepción: el cartero ya puede llamar.
        for i in 0..QSIZE as u64 {
            desc(RX_RING, i, net.dma_pa + RX_BUFS + i * BUF_SZ, BUF_SZ as u32, 2); // WRITE
            dma_write::<u16>(RX_RING + 128 + 4 + i * 2, i as u16);
        }
        net.rx_avail = QSIZE as u16;
        fence(Ordering::SeqCst);
        dma_write::<u16>(RX_RING + 128 + 2, net.rx_avail);
        reg_write(QUEUE_NOTIFY, 0);

        user::irq_subscribe(irq);
        net
    }

    fn irq_drain(&mut self) {
        reg_write(INT_ACK, reg_read(INT_STATUS));
        user::irq_ack(self.irq);
    }

    /// ¿Hay una trama recibida? Devuelve (id de buffer, longitud de trama).
    fn rx_pop(&mut self) -> Option<(u64, usize)> {
        let used_idx: u16 = dma_read(RX_RING + 4096 + 2);
        if used_idx == self.rx_used {
            return None;
        }
        let slot = (self.rx_used as u64 % QSIZE as u64) * 8;
        let id: u32 = dma_read(RX_RING + 4096 + 4 + slot);
        let len: u32 = dma_read(RX_RING + 4096 + 4 + slot + 4);
        self.rx_used = self.rx_used.wrapping_add(1);
        fence(Ordering::SeqCst);
        (len as usize > VNET_HDR).then_some((id as u64, len as usize - VNET_HDR))
    }

    /// Devuelve el buffer `id` al anillo de recepción.
    fn rx_repost(&mut self, id: u64) {
        dma_write::<u16>(RX_RING + 128 + 4 + (self.rx_avail as u64 % QSIZE as u64) * 2, id as u16);
        fence(Ordering::SeqCst);
        self.rx_avail = self.rx_avail.wrapping_add(1);
        dma_write::<u16>(RX_RING + 128 + 2, self.rx_avail);
        reg_write(QUEUE_NOTIFY, 0);
    }

    /// Transmite la trama ya escrita en TX_BUF (tras la cabecera virtio).
    fn tx(&mut self, frame_len: usize) {
        for i in 0..VNET_HDR as u64 {
            dma_write::<u8>(TX_BUF + i, 0);
        }
        desc(TX_RING, 0, self.dma_pa + TX_BUF, (VNET_HDR + frame_len) as u32, 0);
        dma_write::<u16>(TX_RING + 128 + 4, 0);
        fence(Ordering::SeqCst);
        self.tx_avail = self.tx_avail.wrapping_add(1);
        dma_write::<u16>(TX_RING + 128 + 2, self.tx_avail);
        fence(Ordering::SeqCst);
        reg_write(QUEUE_NOTIFY, 1);
        // Esperar a que el dispositivo consuma (reutilizamos el buffer).
        // OJO: este receive puede tragarse una notificación que también
        // anunciaba paquetes RX — por eso todo el mundo sondea el anillo
        // antes de dormirse (la cicatriz del wakeup perdido, cap. 17).
        let mut msg = Message::new(0);
        while dma_read::<u16>(TX_RING + 4096 + 2) == self.tx_used {
            // Despertador defensivo (cap. 32): si la IRQ se pierde en una
            // carrera, el timer convierte la espera eterna en un sondeo.
            user::timer_set(5);
            user::receive(FROM_KERNEL as u64, &mut msg);
            self.irq_drain();
        }
        self.tx_used = dma_read::<u16>(TX_RING + 4096 + 2);
    }
}

// --------------------------------------------------- la pila de red -----

fn be16(v: u16) -> [u8; 2] {
    v.to_be_bytes()
}
fn rd16(b: &[u8], o: usize) -> u16 {
    u16::from_be_bytes([b[o], b[o + 1]])
}
fn rd32(b: &[u8], o: usize) -> u32 {
    u32::from_be_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

/// El checksum de Internet (RFC 1071), por partes: acumular regiones
/// (la última puede ser impar) y rematar. TCP lo exige con una
/// pseudo-cabecera; de ahí la versión acumulable.
fn csum_add(mut sum: u32, data: &[u8]) -> u32 {
    let mut i = 0;
    while i + 1 < data.len() {
        sum += rd16(data, i) as u32;
        i += 2;
    }
    if i < data.len() {
        sum += (data[i] as u32) << 8;
    }
    sum
}

fn csum_fin(mut sum: u32) -> u16 {
    while sum >> 16 != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

fn csum(data: &[u8]) -> u16 {
    csum_fin(csum_add(0, data))
}

/// Caché ARP minúscula: solo hablamos con el gateway y el DNS.
static mut ARP: [(u32, [u8; 6], bool); 2] = [(GW_IP, [0; 6], false), (DNS_IP, [0; 6], false)];

fn arp_cache() -> &'static mut [(u32, [u8; 6], bool); 2] {
    unsafe { &mut *core::ptr::addr_of_mut!(ARP) }
}

fn eth_header(out: &mut [u8], dst: &[u8; 6], mac: &[u8; 6], ethertype: u16) {
    out[0..6].copy_from_slice(dst);
    out[6..12].copy_from_slice(mac);
    out[12..14].copy_from_slice(&be16(ethertype));
}

/// Envía una petición ARP "¿quién tiene `ip`?".
fn arp_request(net: &mut Net, ip: u32) {
    let f = buf_slice(TX_BUF + VNET_HDR as u64, 42);
    eth_header(f, &[0xff; 6], &net.mac.clone(), 0x0806);
    f[14..22].copy_from_slice(&[0, 1, 8, 0, 6, 4, 0, 1]); // eth/ipv4/req
    let mac = net.mac;
    f[22..28].copy_from_slice(&mac);
    f[28..32].copy_from_slice(&OUR_IP.to_be_bytes());
    f[32..38].fill(0);
    f[38..42].copy_from_slice(&ip.to_be_bytes());
    net.tx(42);
}

/// Procesa una trama recibida. Devuelve Some(..) si era un UDP para
/// nosotros: (puerto destino, ip origen, puerto origen, offset, len)
/// con offset/len señalando la carga DENTRO del buffer de recepción.
fn handle_frame(net: &mut Net, buf_off: u64, len: usize) -> Option<(u16, u32, u16, u64, usize)> {
    let f = buf_slice(buf_off, len);
    if len < 14 {
        return None;
    }
    match rd16(f, 12) {
        0x0806 if len >= 42 => {
            // ARP. ¿Respuesta? A la caché. ¿Petición por nuestra IP? Contestar.
            let op = rd16(f, 20);
            let sender_ip = rd32(f, 28);
            let mut sender_mac = [0u8; 6];
            sender_mac.copy_from_slice(&f[22..28]);
            for e in arp_cache().iter_mut() {
                if e.0 == sender_ip {
                    e.1 = sender_mac;
                    e.2 = true;
                }
            }
            if op == 1 && rd32(f, 38) == OUR_IP {
                let mac = net.mac;
                let r = buf_slice(TX_BUF + VNET_HDR as u64, 42);
                eth_header(r, &sender_mac, &mac, 0x0806);
                r[14..22].copy_from_slice(&[0, 1, 8, 0, 6, 4, 0, 2]); // reply
                r[22..28].copy_from_slice(&mac);
                r[28..32].copy_from_slice(&OUR_IP.to_be_bytes());
                r[32..38].copy_from_slice(&sender_mac);
                r[38..42].copy_from_slice(&sender_ip.to_be_bytes());
                net.tx(42);
            }
            None
        }
        0x0800 if len >= 34 => {
            // IPv4, solo para nosotros, sin fragmentos.
            let ihl = ((f[14] & 0xf) as usize) * 4;
            if rd32(f, 30) != OUR_IP {
                return None;
            }
            if f[23] == 6 {
                tcp_input(net, f, len); // TCP (cap. 22)
                return None;
            }
            if f[23] != 17 {
                return None;
            }
            let udp = 14 + ihl;
            if len < udp + 8 {
                return None;
            }
            let src_ip = rd32(f, 26);
            let src_port = rd16(f, udp);
            let dst_port = rd16(f, udp + 2);
            let ulen = (rd16(f, udp + 4) as usize).saturating_sub(8);
            let ulen = ulen.min(len - udp - 8);
            Some((dst_port, src_ip, src_port, buf_off + (udp + 8) as u64, ulen))
        }
        _ => None,
    }
}

/// MAC del siguiente salto para `dst_ip` (ARP con reintentos).
fn next_hop_mac(net: &mut Net, dst_ip: u32) -> Option<[u8; 6]> {
    let hop = if dst_ip & 0xffff_ff00 == 0x0a00_0200 { dst_ip } else { GW_IP };
    // El DNS y el gateway comparten caché; otro destino usa la del gateway.
    let want = if hop == DNS_IP { DNS_IP } else { GW_IP };
    for _try in 0..4 {
        if let Some(e) = arp_cache().iter().find(|e| e.0 == want && e.2) {
            return Some(e.1);
        }
        arp_request(net, want);
        // Dar unas vueltas al cartero: slirp contesta casi al instante.
        // OJO con el wakeup perdido: tx() pudo consumir la notificación
        // que también anunciaba la respuesta — por eso se mira el anillo
        // ANTES de dormirse, siempre.
        let mut msg = Message::new(0);
        for _ in 0..8 {
            while let Some((id, len)) = net.rx_pop() {
                let _ = handle_frame(net, RX_BUFS + id * BUF_SZ + VNET_HDR as u64, len);
                net.rx_repost(id);
            }
            if arp_cache().iter().any(|e| e.0 == want && e.2) {
                break;
            }
            // Despertador defensivo (cicatriz del cap. 32): jamás esperar
            // al hardware sin alarma — un wakeup perdido sería eterno.
            user::timer_set(5);
            user::receive(FROM_KERNEL as u64, &mut msg);
            net.irq_drain();
        }
    }
    arp_cache().iter().find(|e| e.0 == want && e.2).map(|e| e.1)
}

/// Escribe la cabecera IPv4 (f[14..34]) con su checksum.
fn ip_header(f: &mut [u8], dst_ip: u32, proto: u8, ip_len: usize) {
    f[14] = 0x45;
    f[15] = 0;
    f[16..18].copy_from_slice(&be16(ip_len as u16));
    f[18..20].copy_from_slice(&be16(0x4b4f));
    f[20..22].copy_from_slice(&be16(0x4000)); // DF
    f[22] = 64;
    f[23] = proto;
    f[24..26].fill(0);
    f[26..30].copy_from_slice(&OUR_IP.to_be_bytes());
    f[30..34].copy_from_slice(&dst_ip.to_be_bytes());
    let ck = csum(&f[14..34]);
    f[24..26].copy_from_slice(&ck.to_be_bytes());
}

// ------------------------------------------------------------- TCP ------
//
// Cliente, UNA conexión, sin retransmisión: entre nosotros y slirp no se
// pierde nada (confesado en el cap. 22 — el temporizador de retransmisión
// es EL ejercicio de TCP). Lo que sí hay: handshake completo, números de
// secuencia, checksum con pseudo-cabecera, ventana real, FIN y RST.

const TCP_RING: usize = 8192;
const MSS: usize = 1460;

const FIN: u8 = 0x01;
const SYN: u8 = 0x02;
const RST: u8 = 0x04;
const PSH: u8 = 0x08;
const ACK: u8 = 0x10;

const SND_BUF: usize = 4096;

struct Tcp {
    state: u8, // 0 cerrado, 1 SYN enviado, 2 establecido
    ip: u32,
    port: u16,
    lport: u16,
    snd_nxt: u32,
    /// Primer byte aún sin reconocer: [snd_una, snd_nxt) vive en sbuf.
    snd_una: u32,
    rcv_nxt: u32,
    ring: [u8; TCP_RING],
    rd: usize,
    len: usize,
    /// Copia de lo no reconocido, indexada por seq % SND_BUF: la materia
    /// prima de la retransmisión (cap. 27).
    sbuf: [u8; SND_BUF],
    // RTT según RFC 6298, en microsegundos. Karn: no muestrear reenvíos.
    srtt: u64,
    rttvar: u64,
    rto: u64,
    rto_deadline: u64, // us; 0 = sin alarma lógica
    sample_seq: u32,
    sample_t0: u64,
    sample_ok: bool,
    syn_tries: u32,
    retrans: u64,
    // El simulador de red mala: descartar 1 de cada N segmentos de datos.
    loss_every: u32,
    loss_ctr: u32,
    peer_fin: bool,
    parked_connect: Option<u32>,
    parked_recv: Option<(u32, u32, usize)>, // (quién, grant, capacidad)
}

static mut TCPC: Tcp = Tcp {
    state: 0,
    ip: 0,
    port: 0,
    lport: 0xC000,
    snd_nxt: 0,
    snd_una: 0,
    rcv_nxt: 0,
    ring: [0; TCP_RING],
    rd: 0,
    len: 0,
    sbuf: [0; SND_BUF],
    srtt: 0,
    rttvar: 0,
    rto: 500_000,
    rto_deadline: 0,
    sample_seq: 0,
    sample_t0: 0,
    sample_ok: false,
    syn_tries: 0,
    retrans: 0,
    loss_every: 0,
    loss_ctr: 0,
    peer_fin: false,
    parked_connect: None,
    parked_recv: None,
};

fn tcp() -> &'static mut Tcp {
    unsafe { &mut *core::ptr::addr_of_mut!(TCPC) }
}

fn reply1(who: u32, tag: u32, v: u64) {
    let mut r = Message::new(tag);
    r.data[0] = v;
    user::send(who, &r);
}

/// Construye y transmite un segmento TCP de la conexión actual, con el
/// número de secuencia dado (los reenvíos usan snd_una; lo nuevo, snd_nxt).
fn tcp_output(net: &mut Net, flags: u8, seq: u32, payload: &[u8]) -> bool {
    let t = tcp();
    // El simulador de red mala (cap. 27): solo pierde segmentos CON datos.
    if !payload.is_empty() && t.loss_every > 0 {
        t.loss_ctr += 1;
        if t.loss_ctr % t.loss_every == 1 || t.loss_every == 1 {
            user::debug_print("[net] (segmento perdido a proposito)\n");
            return true; // fingimos haberlo enviado: que lo cure el RTO
        }
    }
    let Some(dst_mac) = next_hop_mac(net, t.ip) else { return false };
    let opt = if flags & SYN != 0 { 4 } else { 0 }; // opción MSS en el SYN
    let th = 20 + opt;
    let ip_len = 20 + th + payload.len();
    let mac = net.mac;
    let f = buf_slice(TX_BUF + VNET_HDR as u64, 14 + ip_len);
    eth_header(f, &dst_mac, &mac, 0x0800);
    ip_header(f, t.ip, 6, ip_len);
    let o = 34;
    f[o..o + 2].copy_from_slice(&be16(t.lport));
    f[o + 2..o + 4].copy_from_slice(&be16(t.port));
    f[o + 4..o + 8].copy_from_slice(&seq.to_be_bytes());
    let ackno = if flags & ACK != 0 { t.rcv_nxt } else { 0 };
    f[o + 8..o + 12].copy_from_slice(&ackno.to_be_bytes());
    f[o + 12] = ((th / 4) as u8) << 4;
    f[o + 13] = flags;
    let wnd = (TCP_RING - t.len).min(0xffff) as u16; // ventana: sitio real
    f[o + 14..o + 16].copy_from_slice(&be16(wnd));
    f[o + 16..o + 20].fill(0); // checksum y urgente: luego / nunca
    if flags & SYN != 0 {
        f[o + 20] = 2;
        f[o + 21] = 4;
        f[o + 22..o + 24].copy_from_slice(&be16(MSS as u16));
    }
    f[o + th..o + th + payload.len()].copy_from_slice(payload);
    // El checksum TCP es OBLIGATORIO, y con pseudo-cabecera: las IPs, el
    // protocolo y la longitud del segmento se suman aunque no viajen aquí.
    let mut pseudo = [0u8; 12];
    pseudo[0..4].copy_from_slice(&OUR_IP.to_be_bytes());
    pseudo[4..8].copy_from_slice(&t.ip.to_be_bytes());
    pseudo[9] = 6;
    pseudo[10..12].copy_from_slice(&be16((th + payload.len()) as u16));
    let ck = csum_fin(csum_add(csum_add(0, &pseudo), &f[o..o + th + payload.len()]));
    f[o + 16..o + 18].copy_from_slice(&ck.to_be_bytes());
    net.tx(14 + ip_len);
    true
}

/// RFC 6298 en enteros: SRTT/RTTVAR y el RTO con sus abrazaderas.
fn rtt_update(rtt: u64) {
    let t = tcp();
    if t.srtt == 0 {
        t.srtt = rtt;
        t.rttvar = rtt / 2;
    } else {
        t.rttvar = (3 * t.rttvar + t.srtt.abs_diff(rtt)) / 4;
        t.srtt = (7 * t.srtt + rtt) / 8;
    }
    t.rto = (t.srtt + (4 * t.rttvar).max(10_000)).clamp(50_000, 3_000_000);
}

/// Arma la alarma lógica y el despertador del kernel.
fn arm_rto() {
    let t = tcp();
    t.rto_deadline = user::now_us() + t.rto;
    user::timer_set((t.rto / 1000).max(10));
}

/// El despertador sonó (o lo comprobamos de pasada): ¿hay que reenviar?
fn tcp_timer_fire(net: &mut Net) {
    let now = user::now_us();
    let t = tcp();
    if t.rto_deadline == 0 || now < t.rto_deadline {
        return;
    }
    if t.state == 1 {
        // El SYN se perdió. Reintentar con paciencia decreciente.
        if t.syn_tries >= 4 {
            t.state = 0;
            t.rto_deadline = 0;
            if let Some(who) = t.parked_connect.take() {
                reply1(who, tag::TCP_CONNECT_R, (-110i64) as u64); // ETIMEDOUT
            }
            return;
        }
        t.syn_tries += 1;
        t.retrans += 1;
        let seq = t.snd_una;
        user::debug_print("[net] RTO: reintentando el SYN\n");
        tcp_output(net, SYN, seq, &[]);
        tcp().rto = (tcp().rto * 2).min(3_000_000);
        arm_rto();
        return;
    }
    if t.state == 2 && t.snd_una != t.snd_nxt {
        // Reenviar un MSS desde snd_una, con backoff y sin muestrear (Karn).
        let unacked = t.snd_nxt.wrapping_sub(t.snd_una) as usize;
        let n = unacked.min(MSS);
        let mut staging = [0u8; MSS];
        for i in 0..n {
            staging[i] = t.sbuf[(t.snd_una as usize + i) % SND_BUF];
        }
        t.retrans += 1;
        t.sample_ok = false;
        let seq = t.snd_una;
        user::debug_print("[net] RTO: retransmitiendo datos\n");
        tcp_output(net, PSH | ACK, seq, &staging[..n]);
        tcp().rto = (tcp().rto * 2).min(3_000_000);
        arm_rto();
    } else {
        t.rto_deadline = 0;
    }
}

/// Entrega datos del anillo al RECV aparcado, si lo hay.
fn tcp_pump() {
    let t = tcp();
    if let Some((who, gid, cap)) = t.parked_recv {
        if t.len > 0 {
            t.parked_recv = None;
            tcp_deliver(who, gid, cap);
        } else if t.peer_fin {
            t.parked_recv = None;
            reply1(who, tag::TCP_RECV_R, 0); // EOF civilizado
        }
    }
}

fn tcp_deliver(who: u32, gid: u32, cap: usize) {
    let t = tcp();
    let n = t.len.min(cap).min(2048);
    let mut tmp = [0u8; 2048];
    for (i, b) in tmp.iter_mut().enumerate().take(n) {
        *b = t.ring[(t.rd + i) % TCP_RING];
    }
    if user::gcopy(who, gid, 0, tmp.as_ptr() as u64, n as u64, true) < 0 {
        reply1(who, tag::TCP_RECV_R, (-14i64) as u64);
        return;
    }
    t.rd = (t.rd + n) % TCP_RING;
    t.len -= n;
    reply1(who, tag::TCP_RECV_R, n as u64);
}

/// Un segmento TCP entrante de la conexión actual.
fn tcp_input(net: &mut Net, f: &[u8], len: usize) {
    let ihl = ((f[14] & 0xf) as usize) * 4;
    let o = 14 + ihl;
    if len < o + 20 {
        return;
    }
    let t = tcp();
    if t.state == 0 {
        return;
    }
    if rd32(f, 26) != t.ip || rd16(f, o) != t.port || rd16(f, o + 2) != t.lport {
        return; // de otra conversación (o de un pasado reciclado)
    }
    let seq = rd32(f, o + 4);
    let flags = f[o + 13];
    let th = ((f[o + 12] >> 4) as usize) * 4;
    let ip_total = rd16(f, 16) as usize;
    let plen = ip_total.saturating_sub(ihl + th).min(len.saturating_sub(o + th));

    if flags & RST != 0 {
        t.state = 0;
        if let Some(who) = t.parked_connect.take() {
            reply1(who, tag::TCP_CONNECT_R, (-104i64) as u64); // ECONNRESET
        }
        if let Some((who, _, _)) = t.parked_recv.take() {
            reply1(who, tag::TCP_RECV_R, (-104i64) as u64);
        }
        return;
    }

    if t.state == 1 && flags & (SYN | ACK) == SYN | ACK {
        t.rcv_nxt = seq.wrapping_add(1);
        t.snd_una = t.snd_nxt; // el SYN quedó reconocido
        t.state = 2;
        t.rto_deadline = 0;
        // El apretón mismo es una muestra de RTT de regalo.
        if t.sample_ok {
            rtt_update(user::now_us().saturating_sub(t.sample_t0));
            tcp().sample_ok = false;
        }
        let ackseq = tcp().snd_nxt;
        tcp_output(net, ACK, ackseq, &[]); // el tercer apretón
        if let Some(who) = tcp().parked_connect.take() {
            reply1(who, tag::TCP_CONNECT_R, 0);
        }
        return;
    }
    if t.state != 2 {
        return;
    }

    // Procesar el ACK: avanzar snd_una, muestrear RTT, soltar la alarma.
    if flags & ACK != 0 {
        let ack = rd32(f, o + 8);
        let adv = ack.wrapping_sub(t.snd_una);
        if adv > 0 && adv <= t.snd_nxt.wrapping_sub(t.snd_una) {
            if t.sample_ok && ack.wrapping_sub(t.sample_seq) as i32 >= 0 {
                rtt_update(user::now_us().saturating_sub(t.sample_t0));
                tcp().sample_ok = false;
            }
            let t = tcp();
            t.snd_una = ack;
            if t.snd_una == t.snd_nxt {
                t.rto_deadline = 0;
                user::timer_set(0);
            } else {
                arm_rto();
            }
        }
    }
    let t = tcp();

    let mut progress = false;
    if plen > 0 && seq == t.rcv_nxt {
        // En orden: al anillo (lo que quepa; lo demás se re-pide solo,
        // porque nuestro ACK corto hará a slirp reenviar).
        let take = plen.min(TCP_RING - t.len);
        for i in 0..take {
            let idx = (t.rd + t.len) % TCP_RING;
            t.ring[idx] = f[o + th + i];
            t.len += 1;
        }
        t.rcv_nxt = t.rcv_nxt.wrapping_add(take as u32);
        progress = true;
    }
    if flags & FIN != 0 && seq.wrapping_add(plen as u32) == t.rcv_nxt {
        t.peer_fin = true;
        t.rcv_nxt = t.rcv_nxt.wrapping_add(1); // el FIN ocupa un número
        progress = true;
    }
    if progress || plen > 0 {
        let seq = tcp().snd_nxt;
        tcp_output(net, ACK, seq, &[]); // ACK nuevo, o re-ACK de duplicados
    }
    tcp_pump();
}

/// Construye y envía un datagrama UDP con la carga ya en `payload`.
fn udp_send(net: &mut Net, dst_ip: u32, dst_port: u16, src_port: u16, payload: &[u8]) -> i64 {
    let Some(dst_mac) = next_hop_mac(net, dst_ip) else {
        return -113; // -EHOSTUNREACH: nadie contestó al ARP
    };
    let ip_len = 20 + 8 + payload.len();
    let mac = net.mac;
    let f = buf_slice(TX_BUF + VNET_HDR as u64, 14 + ip_len);
    eth_header(f, &dst_mac, &mac, 0x0800);
    // IPv4: versión 4, IHL 5, TTL 64, proto UDP.
    f[14] = 0x45;
    f[15] = 0;
    f[16..18].copy_from_slice(&be16(ip_len as u16));
    f[18..20].copy_from_slice(&be16(0x4b4f)); // ident: "KO"
    f[20..22].copy_from_slice(&be16(0x4000)); // DF
    f[22] = 64;
    f[23] = 17;
    f[24..26].fill(0);
    f[26..30].copy_from_slice(&OUR_IP.to_be_bytes());
    f[30..34].copy_from_slice(&dst_ip.to_be_bytes());
    let ck = csum(&f[14..34]);
    f[24..26].copy_from_slice(&ck.to_be_bytes());
    // UDP: checksum 0 = "no lo calculé", y es perfectamente legal en v4.
    f[34..36].copy_from_slice(&be16(src_port));
    f[36..38].copy_from_slice(&be16(dst_port));
    f[38..40].copy_from_slice(&be16((8 + payload.len()) as u16));
    f[40..42].fill(0);
    f[42..42 + payload.len()].copy_from_slice(payload);
    net.tx(14 + ip_len);
    0
}

// ------------------------------------------------- el bucle servidor ----

/// RECV aparcados: (quién, puerto, grant id, capacidad).
static mut PARKED: [Option<(u32, u16, u32, usize)>; 8] = [None; 8];

fn parked() -> &'static mut [Option<(u32, u16, u32, usize)>; 8] {
    unsafe { &mut *core::ptr::addr_of_mut!(PARKED) }
}

/// Entrega un UDP recibido a quien lo esperaba (gcopy a su grant).
fn deliver(dst_port: u16, src_ip: u32, src_port: u16, pay_off: u64, len: usize) {
    for slot in parked().iter_mut() {
        if let Some((who, port, gid, cap)) = *slot {
            if port == dst_port {
                let n = len.min(cap);
                let r = user::gcopy(who, gid, 0, DMA_VA + pay_off, n as u64, true);
                let mut reply = Message::new(tag::NET_UDP_RECV_R);
                reply.data[0] = if r < 0 { r as u64 } else { n as u64 };
                reply.data[1] = src_ip as u64;
                reply.data[2] = src_port as u64;
                user::send(who, &reply);
                *slot = None;
                return;
            }
        }
    }
    // Nadie escuchaba ese puerto: el datagrama se evapora (es UDP).
}

fn poll_rx(net: &mut Net) {
    while let Some((id, len)) = net.rx_pop() {
        let off = RX_BUFS + id * BUF_SZ + VNET_HDR as u64;
        if let Some((dport, sip, sport, pay, plen)) = handle_frame(net, off, len) {
            deliver(dport, sip, sport, pay, plen);
        }
        net.rx_repost(id);
    }
}

#[no_mangle]
pub extern "C" fn umain(mmio_pa: u64, irq: u64) -> ! {
    let mut net = Net::init(mmio_pa, irq as u32);
    user::debug_print("[net] virtio-net listo (10.0.2.15)\n");
    // Calentar la caché ARP del gateway desde el arranque.
    let _ = next_hop_mac(&mut net, GW_IP);

    let mut msg = Message::new(0);
    loop {
        // Mirar el anillo antes de dormirse: una notificación consumida
        // dentro de tx() pudo traer también paquetes (wakeup perdido).
        poll_rx(&mut net);
        // Y lo mismo con la alarma: comprobarla y re-armarla por si su
        // notificación se la tragó una espera de transmisión.
        tcp_timer_fire(&mut net);
        if tcp().rto_deadline != 0 {
            let now = user::now_us();
            user::timer_set((tcp().rto_deadline.saturating_sub(now) / 1000).max(10));
        }
        let from = user::receive(ANY, &mut msg);
        if from < 0 {
            continue;
        }
        if from as u32 == FROM_KERNEL && msg.tag == TAG_NOTIFY {
            net.irq_drain();
            poll_rx(&mut net);
            if msg.data[0] & kos_abi::NOTIF_TIMER != 0 {
                tcp_timer_fire(&mut net);
            }
            continue;
        }
        let from = from as u32;
        let mut reply = Message::new(0);
        reply.corr = msg.corr;

        match msg.tag {
            tag::NET_UDP_SEND => {
                reply.tag = tag::NET_UDP_SEND_R;
                let (ip, ports, len, gid) =
                    (msg.data[0] as u32, msg.data[1], msg.data[2] as usize, msg.data[3] as u32);
                let mut payload = [0u8; 1024];
                let n = len.min(1024);
                reply.data[0] = (if user::gcopy(from, gid, 0, payload.as_mut_ptr() as u64, n as u64, false) < 0 {
                    -14i64 // EFAULT
                } else {
                    udp_send(&mut net, ip, (ports >> 16) as u16, ports as u16, &payload[..n])
                }) as u64;
            }
            tag::NET_UDP_RECV => {
                let (port, gid, cap) =
                    (msg.data[0] as u16, msg.data[1] as u32, msg.data[2] as usize);
                if let Some(slot) = parked().iter_mut().find(|s| s.is_none()) {
                    *slot = Some((from, port, gid, cap));
                } else {
                    reply.tag = tag::NET_UDP_RECV_R;
                    reply.data[0] = (-11i64) as u64; // EAGAIN
                    user::send(from, &reply);
                }
                poll_rx(&mut net); // por si ya había llegado
                continue;
            }
            tag::NET_INFO => {
                reply.tag = tag::NET_INFO_R;
                reply.data[0] = OUR_IP as u64;
                reply.data[1] = GW_IP as u64;
                reply.data[2] = DNS_IP as u64;
            }

            // ---- TCP (cap. 22) ------------------------------------------
            tag::TCP_CONNECT => {
                let t = tcp();
                if t.state != 0 {
                    reply1(from, tag::TCP_CONNECT_R, (-16i64) as u64); // EBUSY
                    continue;
                }
                t.ip = msg.data[0] as u32;
                t.port = msg.data[1] as u16;
                t.lport = t.lport.wrapping_add(1).max(0xC000); // puerto nuevo por conexión
                t.snd_nxt = 0x4b4f_0000;
                t.snd_una = 0x4b4f_0000;
                t.rcv_nxt = 0;
                t.rd = 0;
                t.len = 0;
                t.peer_fin = false;
                t.parked_recv = None;
                t.srtt = 0;
                t.rttvar = 0;
                t.rto = 500_000;
                t.syn_tries = 0;
                t.retrans = 0;
                t.sample_seq = t.snd_nxt.wrapping_add(1);
                t.sample_t0 = user::now_us();
                t.sample_ok = true; // el SYN/ACK será la primera muestra
                t.state = 1;
                let iss = t.snd_nxt;
                if !tcp_output(&mut net, SYN, iss, &[]) {
                    tcp().state = 0;
                    reply1(from, tag::TCP_CONNECT_R, (-113i64) as u64);
                    continue;
                }
                let t = tcp();
                t.snd_nxt = t.snd_nxt.wrapping_add(1); // el SYN ocupa un número
                t.parked_connect = Some(from); // contestamos con el SYN/ACK
                arm_rto();
                continue;
            }

            tag::TCP_SEND => {
                let (len, gid) = (msg.data[0], msg.data[1] as u32);
                let t = tcp();
                if t.state != 2 {
                    reply1(from, tag::TCP_SEND_R, (-107i64) as u64); // ENOTCONN
                    continue;
                }
                let mut staging = [0u8; MSS];
                let mut done = 0u64;
                while done < len {
                    let t = tcp();
                    let in_flight = t.snd_nxt.wrapping_sub(t.snd_una) as usize;
                    let n = ((len - done) as usize).min(MSS).min(SND_BUF - in_flight);
                    if n == 0 {
                        break; // buffer de reenvío lleno: escritura parcial
                    }
                    if user::gcopy(from, gid, done, staging.as_mut_ptr() as u64, n as u64, false) < 0 {
                        break;
                    }
                    // Guardar ANTES de transmitir: si se pierde, de aquí renace.
                    for i in 0..n {
                        let idx = (t.snd_nxt as usize + i) % SND_BUF;
                        t.sbuf[idx] = staging[i];
                    }
                    if !t.sample_ok {
                        t.sample_seq = t.snd_nxt.wrapping_add(n as u32);
                        t.sample_t0 = user::now_us();
                        t.sample_ok = true;
                    }
                    let seq = t.snd_nxt;
                    if !tcp_output(&mut net, PSH | ACK, seq, &staging[..n]) {
                        break;
                    }
                    tcp().snd_nxt = tcp().snd_nxt.wrapping_add(n as u32);
                    done += n as u64;
                }
                if tcp().snd_una != tcp().snd_nxt {
                    arm_rto();
                }
                reply1(from, tag::TCP_SEND_R, done);
                continue;
            }

            tag::TCP_RECV => {
                let (gid, cap) = (msg.data[0] as u32, msg.data[1] as usize);
                let t = tcp();
                if t.len > 0 {
                    tcp_deliver(from, gid, cap);
                } else if t.peer_fin {
                    reply1(from, tag::TCP_RECV_R, 0);
                } else if t.state != 2 {
                    reply1(from, tag::TCP_RECV_R, (-107i64) as u64);
                } else if t.parked_recv.is_none() {
                    t.parked_recv = Some((from, gid, cap));
                } else {
                    reply1(from, tag::TCP_RECV_R, (-16i64) as u64);
                }
                continue;
            }

            tag::TCP_CLOSE => {
                if tcp().state == 2 {
                    let seq = tcp().snd_nxt;
                    tcp_output(&mut net, FIN | ACK, seq, &[]);
                }
                let t = tcp();
                if t.retrans > 0 {
                    user::debug_print("[net] conexion cerrada con retransmisiones\n");
                }
                t.state = 0;
                t.rto_deadline = 0;
                user::timer_set(0);
                t.parked_connect = None;
                t.parked_recv = None;
                reply1(from, tag::TCP_CLOSE_R, 0);
                continue;
            }

            tag::NET_LOSS => {
                let t = tcp();
                t.loss_every = msg.data[0] as u32;
                t.loss_ctr = 0;
                reply1(from, tag::NET_LOSS_R, 0);
                continue;
            }
            _ => continue,
        }
        user::send(from, &reply);
    }
}
