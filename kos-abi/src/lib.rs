//! kos-abi: el contrato entre el microkernel y sus agentes.
//!
//! Este crate lo compilan ambos mundos: el kernel (para implementar) y los
//! agentes en espacio de usuario (para invocar). Contiene el formato del
//! mensaje, los números de syscall nativos y las identidades conocidas.

#![no_std]

/// El mensaje: 64 bytes exactos, el átomo de comunicación de K OS.
///
/// `from` lo escribe SIEMPRE el kernel (nadie puede falsificar remitente).
/// `tag` y `corr` (correlación petición↔respuesta) son convención entre
/// agentes; `data` es la carga útil.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Message {
    pub from: u32,
    pub tag: u32,
    pub corr: u64,
    pub data: [u64; 6],
}

impl Message {
    pub const fn new(tag: u32) -> Message {
        Message { from: 0, tag, corr: 0, data: [0; 6] }
    }
}

// Verificación en compile-time del tamaño pactado.
const _: () = assert!(core::mem::size_of::<Message>() == 64);

/// Remitente "kernel": las notificaciones (IRQs, eventos) vienen de aquí.
pub const FROM_KERNEL: u32 = u32::MAX;

/// Filtro de receive: aceptar de cualquiera.
pub const ANY: u64 = u64::MAX;

/// Tags reservados por el kernel.
pub const TAG_NOTIFY: u32 = 0xFFFF_0001;
/// Bit de notificación del timer (cap. 27): data[0] & (1<<63).
pub const NOTIF_TIMER: u64 = 1 << 63;
/// Un receive bloqueado fue interrumpido por una señal (cap. 20): el
/// kernel devuelve este mensaje sintético en lugar de correo real.
pub const TAG_INTR: u32 = 0xFFFF_0002;
pub const EINTR: i64 = -4;

/// Números de syscall NATIVOS de K OS (rango 0x1000+, lejos de los de
/// Linux que usa el puente POSIX).
pub mod sys {
    /// send(dst: AgentId, msg: *const Message) -> 0 | -errno. Asíncrono:
    /// encola; bloquea solo si el buzón del destino está lleno.
    pub const SEND: u64 = 0x1001;
    /// receive(filtro: ANY|AgentId, buf: *mut Message) -> remitente.
    /// Bloquea hasta que haya mensaje. Las notificaciones van primero.
    pub const RECEIVE: u64 = 0x1002;
    /// reap(slot): liberar el slot (y la pila de kernel) de un agente
    /// MUERTO. Solo privilegiados; lo invoca el PEA al completar un wait.
    pub const AGENT_REAP: u64 = 0x1003;
    /// irq_subscribe(irq) — la IRQ llegará como notificación (bit irq%64).
    pub const IRQ_SUBSCRIBE: u64 = 0x1010;
    /// irq_ack(irq) — re-habilita la línea tras atender el dispositivo.
    pub const IRQ_ACK: u64 = 0x1011;
    /// map_phys(pa, va, len) — mapear MMIO en el dominio del llamador.
    /// Solo agentes privilegiados (los del boot image).
    pub const MAP_PHYS: u64 = 0x1020;
    /// alloc_dma(va, len) → pa. Memoria físicamente contigua, mapeada en
    /// `va` del llamador, con su física de vuelta (para los anillos y
    /// buffers que el dispositivo virtio lee por detrás del MMU).
    /// Solo agentes privilegiados.
    pub const ALLOC_DMA: u64 = 0x1021;
    /// Dominios aparcados (cap. 32): el cargador vive en el PEA, el
    /// kernel solo presta el mecanismo. Solo privilegiados.
    /// as_new() → handle de un espacio de direcciones en construcción.
    pub const AS_NEW: u64 = 0x1070;
    /// as_map(handle, va, len, perms): 0=RO, 1=RW, 2=RX — W+X es
    /// IRREPRESENTABLE en la codificación: el invariante vive aquí.
    pub const AS_MAP: u64 = 0x1071;
    /// as_write(handle, va, src_va, len): copia del dominio del llamador
    /// al aparcado.
    pub const AS_WRITE: u64 = 0x1072;
    /// as_free(handle): abortar una construcción.
    pub const AS_FREE: u64 = 0x1073;
    /// timer_set(ms): dentro de `ms` milisegundos, el kernel enciende el
    /// bit 63 de notificaciones del llamador (cap. 27). 0 = cancelar.
    pub const TIMER_SET: u64 = 0x1060;
    /// mem_info() → nº de marcos físicos libres. Instrumentación para la
    /// demo de copy-on-write (cap. 12): medir cuánto cuesta un fork.
    pub const MEM_INFO: u64 = 0x1030;

    /// Volcado forense de la tabla de agentes a la consola del kernel.
    pub const AGENT_DUMP: u64 = 0x1032;
    /// time_now() → segundos UNIX (PL031 del arranque + uptime). El reloj
    /// de pared de los agentes FS: ext2 estampa mtimes con esto (cap. 42).
    pub const TIME_NOW: u64 = 0x1031;
    /// sig_post(slot, señal): encender una señal POSIX en otro agente.
    /// Solo privilegiados — lo usa el PEA para repartir el Ctrl-C.
    pub const SIG_POST: u64 = 0x1040;
    /// grant(peer, va, len, flags bit0=W) → id: "peer puede copiar de/a
    /// este rango de mi memoria". El control viaja en mensajes; los
    /// datos, por aquí (cap. 15).
    pub const GRANT: u64 = 0x1050;
    /// grant_revoke(id).
    pub const GRANT_REVOKE: u64 = 0x1051;
    /// grant_forward(owner, id, nuevo_peer, off, len) → mi id: reexportar
    /// (acotada) una ventana sobre un grant recibido, al siguiente
    /// eslabón de la cadena de servicio.
    pub const GRANT_FORWARD: u64 = 0x1052;
    /// gcopy(owner, id, off, va_local, len, flags bit0=escribir en el
    /// grant) → bytes copiados. El kernel verifica la cadena entera.
    pub const G_COPY: u64 = 0x1053;
    /// putc de depuración (se irá cuando exista el agente tty).
    pub const DEBUG_PUTC: u64 = 1000;
    /// exit(code) — número de Linux, compartido con el puente POSIX.
    pub const EXIT: u64 = 93;
}

/// Errores (negativos, estilo errno).
pub const ESRCH: i64 = -3; // ese agente no existe
pub const EINVAL: i64 = -22;
pub const EPERM: i64 = -1;

/// Donde vive la pila de todo programa (la comparten kernel y PEA).
pub const STACK_TOP: u64 = 0x8000_0000;
// 512 KB: coreutils guarda buffers de un cuarto de MB EN LA PILA (su
// wc murió 263 KB por debajo del tope con las 16 páginas de antes).
pub const STACK_PAGES: u64 = 128;

/// Identidades conocidas: los agentes del sistema viven en slots fijos,
/// como los "well-known grains" de Orleans. El 0 es el idle del kernel.
pub mod agents {
    pub const PEA: u32 = 1; // emulación POSIX (procesos)
    pub const VFS: u32 = 2; // sistema de archivos virtual
    pub const TTY: u32 = 3; // driver de consola (PL011)
    pub const RAMFS: u32 = 4; // sistema de archivos del initramfs
    pub const BLK: u32 = 5; // driver de disco virtio-blk
    pub const EXT2: u32 = 6; // sistema de archivos del disco
    pub const SILO: u32 = 7; // runtime de agentes ligeros
    pub const NET: u32 = 8; // driver de red virtio-net + UDP/IP mínimo
    pub const BLK2: u32 = 9; // el MISMO binario blk, segundo disco (cap. 29)
    pub const EXT2B: u32 = 10; // el MISMO binario ext2, sobre el blk2
    pub const SILO2: u32 = 11; // segundo silo: destino de migraciones (cap. 30)
    pub const GDIR: u32 = 12; // el directorio de grains (cap. 31)
    pub const RNG: u32 = 13; // driver de entropía virtio-rng (cap. 33)
    pub const INPUT: u32 = 14; // driver de teclado virtio-input (cap. 34)
    pub const GPU: u32 = 15; // driver de pantalla virtio-gpu (cap. 35)
    pub const NINEP: u32 = 16; // cliente 9P sobre virtio-9p (cap. 36)
}

/// El vocabulario entre agentes. data[] según el tag.
///
/// Convención: los datos en bruto viajan inline, hasta 32 bytes por
/// mensaje (data[1]=len, data[2..6]=bytes). Para tramos grandes, desde
/// el cap. 15 el control viaja en el mensaje y los datos cruzan por un
/// grant (tags *_BIG): una copia directa entre dominios, autorizada y
/// verificada por el kernel.
pub mod tag {
    /// Escribir en un fd. data[0]=fd, data[1]=len (≤32), data[2..6]=bytes.
    pub const WRITE: u32 = 0x10;
    /// Respuesta a WRITE. data[0]=resultado (i64: bytes o -errno).
    pub const WRITE_R: u32 = 0x11;
    /// Abrir: data[0]=flags, bytes = ruta (≤32). → OPEN_R.
    pub const OPEN: u32 = 0x12;
    /// data[0] = fd (≥0) o -errno.
    pub const OPEN_R: u32 = 0x13;
    /// Leer: data[0]=fd. → READ_R con bytes inline (len 0 = EOF).
    /// Convención de flujo: si READ_R llega con corr=1, el fd es un flujo
    /// (pipe): entregar lo que haya y no pedir más trozos.
    pub const READ: u32 = 0x14;
    pub const READ_R: u32 = 0x15;
    /// Cerrar: data[0]=fd.
    pub const CLOSE: u32 = 0x16;
    pub const CLOSE_R: u32 = 0x17;
    /// Entrada n de un directorio: data[0]=fd, data[1]=índice. → bytes =
    /// nombre; data[0]=tipo (4=dir, 8=archivo); len 0 = no hay más.
    pub const READDIR: u32 = 0x18;
    pub const READDIR_R: u32 = 0x19;
    /// Metadatos: data[0]=fd. → data[0]=tamaño, data[1]=modo.
    pub const STAT: u32 = 0x1a;
    pub const STAT_R: u32 = 0x1b;

    // --- Pipes y descriptores (cap. 13) -----------------------------------
    /// Crear una tubería. → PIPE_R: data[0]=fd lectura, data[1]=fd escritura
    /// (o data[0] = -errno).
    pub const PIPE: u32 = 0x60;
    pub const PIPE_R: u32 = 0x61;
    /// Duplicar descriptor: data[0]=oldfd, data[1]=newfd (u64::MAX = el más
    /// bajo libre). → DUP3_R: data[0] = newfd o -errno.
    pub const DUP3: u32 = 0x62;
    pub const DUP3_R: u32 = 0x63;
    /// Aviso del puente en fork: data[0] = id del hijo. El hijo hereda la
    /// tabla de descriptores del remitente (el padre). Sin respuesta.
    pub const FD_FORK: u32 = 0x64;
    /// Aviso del puente al morir un proceso: cerrar todos los descriptores
    /// del remitente. Sin respuesta.
    pub const FD_EXIT: u32 = 0x65;

    // --- Señales (cap. 14) ------------------------------------------------
    /// El tty vio un Ctrl-C: que el PEA decida quién es el primer plano
    /// y le reparta el SIGINT. Sin respuesta.
    pub const TTY_INT: u32 = 0x70;
    /// Del VFS al tty: el agente data[0] murió — olvida sus READ
    /// pendientes, o un fantasma se comerá la próxima línea tecleada.
    pub const TTY_CANCEL: u32 = 0x71;

    // --- lseek (cap. 21) ---------------------------------------------------
    /// data[0]=fd, data[1]=offset (i64), data[2]=whence (0 SET, 1 CUR,
    /// 2 END). → SEEK_R: data[0]=posición nueva o -errno.
    pub const SEEK: u32 = 0x7a;
    pub const SEEK_R: u32 = 0x7b;

    // --- La tabla de montajes (cap. 29) -------------------------------------
    /// Censo: data[0]=n → prefijo inline, data[0]=agente FS, data[1]=vivo.
    pub const MOUNTS: u32 = 0xa2;
    pub const MOUNTS_R: u32 = 0xa3;
    /// Montar: bytes=prefijo (sin barras), data[0]=agente FS. → 0/-errno.
    pub const MOUNT_ADD: u32 = 0xa4;
    pub const MOUNT_ADD_R: u32 = 0xa5;
    /// Desmontar: bytes=prefijo. → 0/-errno.
    pub const UMOUNT: u32 = 0xa6;
    pub const UMOUNT_R: u32 = 0xa7;

    // --- exec como servicio (cap. 32) ---------------------------------------
    /// Puente → PEA: "constrúyeme la imagen de este binario".
    /// bytes=ruta. → EXEC_R: data[0]=handle o -errno, data[1]=entry,
    /// data[2]=fin de imagen.
    pub const EXEC_REQ: u32 = 0xae;
    pub const EXEC_R: u32 = 0xaf;

    // --- entropía (cap. 33) -------------------------------------------------
    /// "Dame hasta data[0] bytes de azar de verdad" (≤32 por mensaje).
    /// → RNG_R: bytes inline; data[1]=cuántos dio el dispositivo.
    pub const RNG_GET: u32 = 0xb0;
    pub const RNG_R: u32 = 0xb1;

    // --- eventos de entrada (cap. 34) ---------------------------------------
    /// "Dame el siguiente evento" (aparca si no hay ninguno).
    /// → INPUT_EV_R: data[0] = type<<48 | code<<32 | value (estilo evdev).
    pub const INPUT_NEXT: u32 = 0xb2;
    pub const INPUT_EV_R: u32 = 0xb3;

    // --- pantalla (cap. 35) -------------------------------------------------
    /// ¿Cuánto mide? → GPU_INFO_R: data[0]=ancho, data[2]=alto.
    pub const GPU_INFO: u32 = 0xb4;
    pub const GPU_INFO_R: u32 = 0xb5;
    /// Rellena un rectángulo en el framebuffer (sin presentar):
    /// data[0]=x, data[2]=y, data[3]=w, data[4]=h, data[5]=0xRRGGBB.
    pub const GPU_RECT: u32 = 0xb6;
    pub const GPU_RECT_R: u32 = 0xb7;
    /// Presenta el framebuffer en pantalla (transfer + flush).
    pub const GPU_FLUSH: u32 = 0xb8;
    pub const GPU_FLUSH_R: u32 = 0xb9;

    // --- El directorio de grains (cap. 31) ----------------------------------
    /// ¿En qué silo vive este nombre? bytes=nombre, data[0]=pista (0 =
    /// que decida la política de hash). Si no existe, LO COLOCA.
    /// → DIR_LOOKUP_R: data[0]=silo.
    pub const DIR_LOOKUP: u32 = 0xa8;
    pub const DIR_LOOKUP_R: u32 = 0xa9;
    /// Mudanza consumada (lo envía el silo origen): bytes=nombre,
    /// data[0]=silo nuevo. → DIR_SET_R.
    pub const DIR_SET: u32 = 0xaa;
    pub const DIR_SET_R: u32 = 0xab;
    /// Censo: data[0]=n → nombre inline, data[0]=silo.
    pub const DIR_LIST: u32 = 0xac;
    pub const DIR_LIST_R: u32 = 0xad;

    // --- unlink / mkdir (cap. 26) ------------------------------------------
    /// bytes = ruta (el VFS resuelve el cwd y enruta al FS).
    pub const UNLINK: u32 = 0x7c;
    pub const UNLINK_R: u32 = 0x7d;
    pub const MKDIR: u32 = 0x7e;
    pub const MKDIR_R: u32 = 0x7f;

    // --- Cancelación de RPCs (cap. 20, EINTR) -----------------------------
    /// "Olvida lo que te pedí": una señal interrumpió al remitente a
    /// mitad de un RPC. El servidor purga lo aparcado del remitente y
    /// contesta ABORT_R — y TODO lo que llegue antes de esa respuesta es
    /// la réplica rancia de la petición interrumpida (gracias al FIFO).
    pub const RPC_ABORT: u32 = 0x78;
    pub const RPC_ABORT_R: u32 = 0x79;

    // --- Directorio actual (cap. 16) --------------------------------------
    /// chdir: bytes = ruta (absoluta o relativa al cwd del remitente).
    /// → CHDIR_R: data[0] = 0 o -errno.
    pub const CHDIR: u32 = 0x74;
    pub const CHDIR_R: u32 = 0x75;
    /// getcwd. → GETCWD_R: bytes = ruta absoluta (sin NUL).
    pub const GETCWD: u32 = 0x76;
    pub const GETCWD_R: u32 = 0x77;

    // --- Red: UDP sobre virtio-net (cap. 17) ------------------------------
    /// Enviar un datagrama: data[0]=IPv4 destino (u32, estilo 0x0A000203),
    /// data[1]=(puerto destino<<16)|puerto origen, data[2]=longitud,
    /// data[3]=grant id (solo-lectura, del remitente) con la carga.
    /// → NET_UDP_SEND_R: data[0]=0 o -errno.
    pub const NET_UDP_SEND: u32 = 0x90;
    pub const NET_UDP_SEND_R: u32 = 0x91;
    /// Esperar un datagrama: data[0]=puerto local, data[1]=grant id (de
    /// escritura, del remitente) donde dejar la carga, data[2]=capacidad.
    /// → NET_UDP_RECV_R: data[0]=bytes o -errno, data[1]=IP origen,
    /// data[2]=puerto origen. (Se aparca hasta que llegue algo.)
    pub const NET_UDP_RECV: u32 = 0x92;
    pub const NET_UDP_RECV_R: u32 = 0x93;
    /// → data[0]=IP propia, data[1]=IP del gateway, data[2]=IP del DNS.
    pub const NET_INFO: u32 = 0x94;
    pub const NET_INFO_R: u32 = 0x95;

    /// Simulador de red mala (cap. 27): data[0]=n descarta 1 de cada n
    /// segmentos de datos salientes (0 = red honesta). → NET_LOSS_R.
    pub const NET_LOSS: u32 = 0xa0;
    pub const NET_LOSS_R: u32 = 0xa1;

    // --- TCP, cliente y de una sola conexión (cap. 22) --------------------
    /// Conectar: data[0]=IP, data[1]=puerto. Se aparca hasta el apretón
    /// de manos. → TCP_CONNECT_R: data[0]=0 o -errno.
    pub const TCP_CONNECT: u32 = 0x96;
    pub const TCP_CONNECT_R: u32 = 0x97;
    /// Enviar: data[0]=len, data[1]=grant id (RO). → data[0]=n o -errno.
    pub const TCP_SEND: u32 = 0x98;
    pub const TCP_SEND_R: u32 = 0x99;
    /// Recibir: data[0]=grant id (RW), data[1]=capacidad. Se aparca si no
    /// hay datos. → data[0]=n (0 = el otro lado cerró) o -errno.
    pub const TCP_RECV: u32 = 0x9c;
    pub const TCP_RECV_R: u32 = 0x9d;
    /// Cerrar (FIN y a otra cosa). → data[0]=0.
    pub const TCP_CLOSE: u32 = 0x9e;
    pub const TCP_CLOSE_R: u32 = 0x9f;

    // --- Transferencia masiva con grants (cap. 15) ------------------------
    /// read() grande: data[0]=fd, data[1]=len, data[2]=grant id (el dueño
    /// es el remitente). → READ_BIG_R: data[0]=bytes (0=EOF) o -errno
    /// (-EAGAIN = "usa el camino de 32 bytes").
    pub const READ_BIG: u32 = 0x80;
    pub const READ_BIG_R: u32 = 0x81;
    /// write() grande, mismo contrato (el grant es de solo lectura).
    pub const WRITE_BIG: u32 = 0x82;
    pub const WRITE_BIG_R: u32 = 0x83;
    /// VFS → FS: data[0]=nodo, data[1]=offset, data[2]=len, data[3]=grant
    /// id reexportado por el VFS. → data[0]=bytes o -errno.
    pub const FREAD_BIG: u32 = 0x84;
    pub const FREAD_BIG_R: u32 = 0x85;
    /// ext2 → blk: data[0]=offset absoluto, data[1]=len, data[2]=grant id
    /// (reexportado por ext2), data[3]=offset dentro del grant.
    pub const BLK_READ_BIG: u32 = 0x86;
    pub const BLK_READ_BIG_R: u32 = 0x87;
    /// Escribir al disco (cap. 21): mismos campos, offset y longitud
    /// múltiplos de 512 (el ext2 escribe bloques enteros desde su caché).
    pub const BLK_WRITE_BIG: u32 = 0x88;
    pub const BLK_WRITE_BIG_R: u32 = 0x89;

    // --- Emulación POSIX (el puente ⇄ PEA) --------------------------------
    /// "He tenido un hijo": data[0] = id del hijo. Sin respuesta.
    pub const PROC_BORN: u32 = 0x30;
    /// "Muero": data[0] = código de salida. Sin respuesta (el agente ya
    /// no existe cuando el PEA lo procesa).
    pub const PROC_EXIT: u32 = 0x31;
    /// wait4: bloquea hasta que un hijo muera. → PROC_WAIT_R.
    pub const PROC_WAIT: u32 = 0x32;
    /// data[0] = pid del hijo (o -ECHILD), data[1] = wstatus.
    pub const PROC_WAIT_R: u32 = 0x33;
    /// getppid. → data[0] = pid del padre (0 si huérfano).
    pub const PROC_PPID: u32 = 0x34;
    pub const PROC_PPID_R: u32 = 0x35;

    // --- Disco (ext2 ⇄ blk) ----------------------------------------------
    /// Leer del disco: data[0]=byte offset absoluto, data[1]=len (≤32).
    /// El driver cachea el sector: leer secuencial es barato.
    pub const BLK_READ: u32 = 0x40;
    /// data[0]=0 ok / -errno; bytes inline.
    pub const BLK_READ_R: u32 = 0x41;

    // --- El silo (runtime de agentes ligeros) -----------------------------
    /// Invocar al actor `nombre` (bytes inline): data[0] = argumento.
    /// Si no existe, el silo lo ACTIVA (actores virtuales a la Orleans).
    pub const SILO_CALL: u32 = 0x50;
    /// data[0] = resultado; data[1]: 1 = el actor acaba de ser reiniciado
    /// por el supervisor; 2 = abandonado (demasiados reinicios: give up).
    pub const SILO_CALL_R: u32 = 0x51;
    /// Censo: data[0] = índice n. → nombre inline (len 0 = no hay más),
    /// data[0] = [63:60] estado (0 activo, 1 dormido en el almacén,
    /// 2 abandonado) | [59:48] eventos de monitor | [47:32] reinicios |
    /// [31:0] mensajes.
    pub const SILO_LIST: u32 = 0x52;
    pub const SILO_LIST_R: u32 = 0x53;
    /// Enlazar dos actores (Erlang): bytes = "a b". Si uno se estrella,
    /// el otro cae con él. → SILO_LINK_R: data[0] = 0 o -errno.
    pub const SILO_LINK: u32 = 0x54;
    pub const SILO_LINK_R: u32 = 0x55;
    /// cast (cap. 28): envío ASÍNCRONO al buzón del actor. bytes=nombre,
    /// data[0]=argumento. → SILO_CAST_R: data[0]=0 (encolado) o -errno.
    /// Los actores ping-*/pong-* se responden entre ellos por sus buzones.
    pub const SILO_CAST: u32 = 0x58;
    pub const SILO_CAST_R: u32 = 0x59;
    /// Migrar (cap. 30): bytes=nombre, data[0]=silo destino. El origen
    /// serializa, ofrece (SILO_TAKE) y borra al recibir el acuse.
    /// → SILO_MIGRATE_R: data[0]=0 o -errno.
    pub const SILO_MIGRATE: u32 = 0x5a;
    pub const SILO_MIGRATE_R: u32 = 0x5b;
    /// Silo→silo: "te ofrezco este actor". bytes=nombre, data[0]=estado,
    /// corr=(abandonado<<63)|(reinicios<<32)|msgs. → data[0]=0 o -errno.
    pub const SILO_TAKE: u32 = 0x5c;
    pub const SILO_TAKE_R: u32 = 0x5d;
    /// Monitorizar (cap. 23): bytes = "vigía objetivo". Cuando el
    /// objetivo caiga, el vigía se entera (su contador de eventos sube)
    /// SIN morir. → SILO_MONITOR_R: data[0] = 0 o -errno.
    pub const SILO_MONITOR: u32 = 0x56;
    pub const SILO_MONITOR_R: u32 = 0x57;

    // --- VFS ⇄ sistemas de archivos (ramfs, ext2) -------------------------
    /// Resolver ruta (bytes inline) → data[0]=id de nodo o -errno,
    /// data[1]=tamaño, data[2]=1 si es directorio.
    pub const LOOKUP: u32 = 0x20;
    pub const LOOKUP_R: u32 = 0x21;
    /// Leer del nodo: data[0]=id, data[1]=offset, data[2]=máx (≤32).
    pub const FREAD: u32 = 0x22;
    pub const FREAD_R: u32 = 0x23;
    /// Entrada n del directorio id: data[0]=id, data[1]=n.
    pub const FREADDIR: u32 = 0x24;
    pub const FREADDIR_R: u32 = 0x25;

    // --- Escritura (cap. 21) — solo la habla el ext2; ramfs: -EROFS ------
    /// Escribir en el nodo: data[0]=id, corr=offset (data[1] lo ocupa la
    /// longitud del payload inline), bytes = datos. → data[0]=n o -errno.
    pub const FWRITE: u32 = 0x26;
    pub const FWRITE_R: u32 = 0x27;
    /// Truncar a cero: data[0]=id (libera bloques de verdad).
    pub const FTRUNC: u32 = 0x28;
    pub const FTRUNC_R: u32 = 0x29;
    /// Crear archivo: bytes=ruta. → data[0]=id o -errno, data[1]=0.
    pub const FCREATE: u32 = 0x2a;
    pub const FCREATE_R: u32 = 0x2b;
    /// Escritura grande: data[0]=id, data[1]=offset, data[2]=len,
    /// data[3]=grant id (solo-lectura). → data[0]=n o -errno.
    pub const FWRITE_BIG: u32 = 0x9a;
    pub const FWRITE_BIG_R: u32 = 0x9b;
    /// Borrar un archivo (cap. 26): bytes=ruta. → data[0]=0 o -errno.
    pub const FUNLINK: u32 = 0x2c;
    pub const FUNLINK_R: u32 = 0x2d;
    /// Crear un directorio (cap. 26): bytes=ruta. → data[0]=0 o -errno.
    pub const FMKDIR: u32 = 0x2e;
    pub const FMKDIR_R: u32 = 0x2f;

    // --- La ventanilla POSIX completa (cap. 38) --------------------------
    // Dos rutas no caben en 64 bytes: la primera viaja ANTES en un
    // PATH_ARG y el servidor la guarda por remitente (puente→VFS) o por
    // operación en vuelo (VFS→FS); el verbo llega después con la segunda.
    /// Primera ruta de una operación de dos: bytes=ruta. → data[0]=0.
    pub const PATH_ARG: u32 = 0xcc;
    pub const PATH_ARG_R: u32 = 0xcd;
    /// Renombrar: bytes=ruta nueva (la vieja via PATH_ARG). → 0 o -errno.
    pub const FRENAME: u32 = 0xba;
    pub const FRENAME_R: u32 = 0xbb;
    /// Crear symlink: bytes=destino (la ruta del enlace via PATH_ARG).
    pub const FSYMLINK: u32 = 0xbc;
    pub const FSYMLINK_R: u32 = 0xbd;
    /// Leer symlink: bytes=ruta. → data[0]=len o -errno, bytes=destino.
    pub const FREADLINK: u32 = 0xbe;
    pub const FREADLINK_R: u32 = 0xbf;
    /// Enlace duro: bytes=ruta nueva (la existente via PATH_ARG).
    pub const FLINK: u32 = 0xc0;
    pub const FLINK_R: u32 = 0xc1;
    // LOOKUP aprende dos cosas sin cambiar de número: data[0]=1 pide NO
    // seguir el symlink final (lstat/readlink/unlink), y la respuesta
    // dice data[2]=2 cuando el nodo es un symlink.

    // Puente → VFS (rutas absolutas o relativas al cwd del dueño; la
    // primera ruta de cada par viaja en un PATH_ARG previo):
    pub const RENAME: u32 = 0xc2;
    pub const RENAME_R: u32 = 0xc3;
    pub const SYMLINK: u32 = 0xc4;
    pub const SYMLINK_R: u32 = 0xc5;
    pub const READLINK: u32 = 0xc6;
    pub const READLINK_R: u32 = 0xc7;
    pub const LINK: u32 = 0xc8;
    pub const LINK_R: u32 = 0xc9;
    /// Control de fd: data[0]=fd, data[1]=op, data[2]=arg.
    /// op 0=F_GETFL, 1=F_SETFL, 2=ftruncate(arg=len), 3=clase del fd
    /// (→ 0 consola, 1 archivo, 2 directorio, 3 tubería).
    pub const FD_CTL: u32 = 0xca;
    pub const FD_CTL_R: u32 = 0xcb;

    // La deuda del fid cache vence (cap. 39): un FS que fabrica sus ids
    // (ninep) necesita saber cuáles siguen EN USO para no reciclarlos.
    // LOOKUP data[0] bit 1 (valor 2) = "retener este id: habrá un fd".
    /// El último fd del id se cerró: el FS puede olvidarlo. data[0]=id.
    pub const FFORGET: u32 = 0xce;
    pub const FFORGET_R: u32 = 0xcf;

    /// Tiempos de archivo (cap. 42): data[0]=id, data[1]=atime, data[2]=mtime
    /// (segundos UNIX). MAX en ambos = consulta pura → la respuesta trae
    /// data[1]=atime, data[2]=mtime. MAX en uno solo = ese campo no se toca.
    pub const FUTIME: u32 = 0xd0;
    pub const FUTIME_R: u32 = 0xd1;
    /// utimensat por ruta (cap. 42): la ruta llegó antes por PATH_ARG
    /// (corr = dirfd+1); data[0]=atime, data[1]=mtime, sentinelas de FUTIME.
    pub const UTIME: u32 = 0xd2;
    pub const UTIME_R: u32 = 0xd3;

    /// Grupos de procesos (cap. 43), política del PEA.
    /// PGID: data[0]=op (0 = setpgid: data[1]=pid data[2]=pgid;
    ///                   1 = getpgid: data[1]=pid) → R data[0]=resultado.
    pub const PGID: u32 = 0xd4;
    pub const PGID_R: u32 = 0xd5;
    /// kill a un grupo entero: data[0]=pgid (0 = el del remitente),
    /// data[1]=señal. → R data[0] = nº de alcanzados, o -ESRCH.
    pub const KILL_GROUP: u32 = 0xd6;
    pub const KILL_GROUP_R: u32 = 0xd7;

    /// Hilos (cap. 44). Al VFS: data[0]=tid nuevo — sus fds son un ALIAS
    /// de los del remitente (el grupo comparte tabla). Sin respuesta.
    pub const FD_THREAD: u32 = 0xd8;
    /// Al PEA: data[0]=tid, data[1]=líder. Contabilidad. Sin respuesta.
    pub const THREAD_BORN: u32 = 0xda;
}

impl Message {
    /// Mete hasta 32 bytes de carga en data[2..6].
    pub fn put_bytes(&mut self, bytes: &[u8]) {
        debug_assert!(bytes.len() <= 32);
        self.data[1] = bytes.len() as u64;
        let mut buf = [0u8; 32];
        buf[..bytes.len()].copy_from_slice(bytes);
        for i in 0..4 {
            self.data[2 + i] = u64::from_le_bytes(buf[i * 8..(i + 1) * 8].try_into().unwrap());
        }
    }

    /// Saca los bytes de data[2..6] (longitud en data[1]).
    pub fn get_bytes(&self, out: &mut [u8; 32]) -> usize {
        for i in 0..4 {
            out[i * 8..(i + 1) * 8].copy_from_slice(&self.data[2 + i].to_le_bytes());
        }
        (self.data[1] as usize).min(32)
    }
}

#[cfg(feature = "user")]
pub mod user;
