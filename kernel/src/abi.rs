//! El puente POSIX: syscalls de Linux traducidas a mensajes.
//!
//! Un binario musl ejecuta `svc #0` con los números de syscall de Linux
//! (x8 < 0x1000). El kernel no sabe de archivos ni de procesos: este
//! módulo convierte cada syscall en la conversación de mensajes
//! equivalente con los agentes del sistema, bloqueando al llamador hasta
//! la respuesta. El binario cree que habló con Linux; en realidad
//! despertó a una pequeña sociedad de actores.

use crate::trap::TrapFrame;
use crate::{ipc, println, task};
use kos_abi::{agents, tag, Message};

// Números de syscall de Linux en AArch64 (asm-generic/unistd.h).
const SYS_GETCWD: u64 = 17;
const SYS_DUP: u64 = 23;
const SYS_CHDIR: u64 = 49;
const SYS_DUP3: u64 = 24;
const SYS_PIPE2: u64 = 59;
const SYS_MKDIRAT: u64 = 34;
const SYS_UNLINKAT: u64 = 35;
const SYS_FACCESSAT: u64 = 48;
const SYS_OPENAT: u64 = 56;
const SYS_LSEEK: u64 = 62;
const SYS_CLOSE: u64 = 57;
const SYS_GETDENTS64: u64 = 61;
const SYS_READ: u64 = 63;
const SYS_WRITE: u64 = 64;
const SYS_WRITEV: u64 = 66;
const SYS_NEWFSTATAT: u64 = 79;
const SYS_FSTAT: u64 = 80;
const SYS_EXIT: u64 = 93;
const SYS_EXIT_GROUP: u64 = 94;
const SYS_SET_TID_ADDRESS: u64 = 96;
const SYS_BRK: u64 = 214;
const SYS_MUNMAP: u64 = 215;
const SYS_MMAP: u64 = 222;
const SYS_MPROTECT: u64 = 226;

const ENOSYS: i64 = -38;
const EFAULT: i64 = -14;
const ENAMETOOLONG: i64 = -36;
const EINTR: i64 = kos_abi::EINTR;

/// Nombres para el log de "syscall desconocida": la herramienta número uno
/// para traer musl a un kernel nuevo.
fn name(n: u64) -> &'static str {
    match n {
        35 => "unlinkat",
        48 => "faccessat",
        439 => "faccessat2",
        56 => "openat",
        57 => "close",
        62 => "lseek",
        63 => "read",
        78 => "readlinkat",
        79 => "newfstatat",
        80 => "fstat",
        98 => "futex",
        113 => "clock_gettime",
        134 => "rt_sigaction",
        135 => "rt_sigprocmask",
        160 => "uname",
        172 => "getpid",
        173 => "getppid",
        174 => "getuid",
        175 => "geteuid",
        176 => "getgid",
        177 => "getegid",
        178 => "gettid",
        220 => "clone",
        221 => "execve",
        222 => "mmap",
        226 => "mprotect",
        260 => "wait4",
        261 => "prlimit64",
        _ => "?",
    }
}

const SYS_GETPID: u64 = 172;
const SYS_GETPPID: u64 = 173;
const SYS_CLONE: u64 = 220;
const SYS_EXECVE: u64 = 221;
const SYS_WAIT4: u64 = 260;

/// El strace de la casa (cap. 38): agente bajo vigilancia (0 = nadie).
/// Se arma a mano desde donde haga falta — p. ej. en sys_execve cuando la
/// ruta termina en el binario sospechoso — y el puente vuelca cada syscall
/// con argumentos y retorno. Así se cazó al carril rápido mintiendo sobre
/// fcntl: la herramienta queda para el siguiente misterio.
pub static STRACE_ID: core::sync::atomic::AtomicU64 =
    core::sync::atomic::AtomicU64::new(0);

/// Segundos UNIX que el PL031 marcaba al arrancar (cap. 40): la base de
/// CLOCK_REALTIME. Cero = máquina sin RTC, y `date` vive en 1970.
pub static RTC_EPOCH: core::sync::atomic::AtomicU64 =
    core::sync::atomic::AtomicU64::new(0);

/// Despacho del puente. Devuelve el valor para x0 del llamador.
pub fn linux_syscall(frame: &mut TrapFrame) -> i64 {
    let n = frame.x[8];
    let (a0, a1, a2) = (frame.x[0], frame.x[1], frame.x[2]);
    let traced = STRACE_ID.load(core::sync::atomic::Ordering::Relaxed)
        == task::current_id() as u64;
    let r = linux_syscall_inner(frame, n, a0, a1, a2);
    if traced && n != 64 {
        // Para las syscalls con ruta (openat 56, newfstatat 79, unlinkat 35,
        // faccessat 48, readlinkat 78), el segundo argumento es la ruta.
        let path_va = match n {
            56 | 79 | 35 | 48 | 78 => a1,
            _ => 0,
        };
        let mut pbuf = [0u8; 64];
        let mut plen = 0;
        if path_va != 0 {
            if copy_from_user_pub(path_va, &mut pbuf) {
                plen = pbuf.iter().position(|&b| b == 0).unwrap_or(64);
            }
        }
        let path = core::str::from_utf8(&pbuf[..plen]).unwrap_or("?");
        println!(
            "[strace] {}({:#x}, {:#x}, {:#x}, {:#x}) \"{}\" = {}",
            name(n), a0, a1, a2, frame.x[3], path, r
        );
    }
    r
}

fn linux_syscall_inner(frame: &mut TrapFrame, n: u64, a0: u64, a1: u64, a2: u64) -> i64 {
    match n {
        // CLONE_THREAD (0x10000): un hilo de verdad (cap. 44). El
        // mecanismo es spawn_thread; la política (grupos, join, muerte)
        // se reparte entre el puente, el PEA y el VFS.
        SYS_CLONE if a0 & 0x10000 != 0 => {
            sys_clone_thread(frame, a0, a1, a2, frame.x[3], frame.x[4])
        }
        // vfork (CLONE_VM|CLONE_VFORK|SIGCHLD = 0x4111): POSIX permite
        // que vfork se comporte como fork, y musl teje vfork Y
        // posix_spawn (y con él popen y system) con exactamente estos
        // flags. Un fork con copia es un sustituto legal: el hijo va a
        // hacer exec o exit enseguida. Cuatro exámenes pagados con una
        // equivalencia del estándar (cap. 42).
        SYS_CLONE if a0 == 0x4111 => sys_fork(frame, a1),
        // CLONE_VM (0x100) a secas = "quiero un HILO": memoria compartida,
        // no copiada. K OS no tiene hilos y fingirlo con un fork sería
        // corrupción silenciosa — cada "hilo" mutando su propia copia.
        // ENOSYS honesto: pthread_create fracasa limpio y libc-test
        // suspende esos exámenes con la verdad por delante (cap. 42).
        SYS_CLONE if a0 & 0x100 != 0 => ENOSYS,
        SYS_CLONE => sys_fork(frame, a1),
        SYS_EXECVE => sys_execve(frame, a0, a1),
        SYS_WAIT4 => sys_wait4(a1),
        // getpid: para un hilo, el pid ES el del líder (cap. 44).
        SYS_GETPID => task::vm_leader(task::current_id()) as i64,
        SYS_GETPPID => {
            let msg = Message::new(tag::PROC_PPID);
            let r = pea_rpc(msg);
            r.data[0] as i64
        }
        SYS_WRITE => sys_write(a0, a1, a2 as usize),
        SYS_WRITEV => sys_writev(a0, a1, a2 as usize),
        SYS_PIPE2 => sys_pipe2(a0),
        SYS_DUP => sys_dup3(a0, u64::MAX),
        SYS_DUP3 => sys_dup3(a0, a1),
        SYS_OPENAT => sys_openat(a0, a1, a2),
        SYS_LSEEK => sys_lseek(a0, a1, a2),
        SYS_CHDIR => sys_chdir(a0),
        SYS_MKDIRAT => sys_path_op(a0, a1, tag::MKDIR, 0),
        // AT_REMOVEDIR (0x200): rmdir viaja por el mismo verbo (cap. 40).
        SYS_UNLINKAT => sys_path_op(a0, a1, tag::UNLINK, (a2 >> 9) & 1),
        SYS_GETCWD => sys_getcwd(a0, a1),
        SYS_CLOSE => sys_close(a0),
        SYS_READ => sys_read(a0, a1, a2 as usize),
        SYS_GETDENTS64 => sys_getdents64(a0, a1, a2 as usize),
        SYS_FSTAT => sys_fstat(a0, a1),
        SYS_NEWFSTATAT => sys_newfstatat(a0, a1, a2, frame.x[3]),
        SYS_FACCESSAT => sys_faccessat(a0, a1),
        // faccessat2: igual que faccessat con flags que aquí no cambian nada
        // (bash la usa en execvp para preguntar si un archivo es ejecutable).
        439 => sys_faccessat(a0, a1),
        SYS_EXIT | SYS_EXIT_GROUP => exit_agent(a0 & 0xff),
        SYS_SET_TID_ADDRESS => {
            // musl registra aquí dónde escribir el 0 de su muerte
            // (CLEARTID del hilo principal). Lo guardamos (cap. 44).
            let cur = task::current_id();
            let table = task::agents();
            if let Some(a) = table[cur].as_mut() {
                a.clear_ctid = a0;
            }
            cur as i64
        }
        168 => {
            // getcpu(cpu*, node*): ¿en qué core corro? (la demo del cap. 19)
            if a0 != 0 {
                copy_to_user(a0, &(crate::cpu::cpu_id() as u32).to_le_bytes());
            }
            if a1 != 0 {
                copy_to_user(a1, &0u32.to_le_bytes());
            }
            0
        }
        113 => {
            // clock_gettime: el contador del timer dividido con cuidado.
            // CLOCK_REALTIME (0) suma la época que el PL031 contó al
            // arrancar (cap. 40): `date` dejó de vivir en 1970.
            let cnt = crate::cpu::read_sysreg!(cntpct_el0);
            let frq = crate::cpu::read_sysreg!(cntfrq_el0).max(1);
            let base = if a0 == 0 {
                RTC_EPOCH.load(core::sync::atomic::Ordering::Relaxed)
            } else {
                0
            };
            let mut ts = [0u8; 16];
            ts[..8].copy_from_slice(&(base + cnt / frq).to_le_bytes());
            ts[8..].copy_from_slice(&((cnt % frq) * 1_000_000_000 / frq).to_le_bytes());
            copy_to_user(a1, &ts);
            0
        }
        278 => sys_getrandom(a0, a1), // entropía del agente rng (cap. 33)
        65 => sys_readv(a0, a1, a2 as usize),
        166 => 0o22, // umask: el valor de toda la vida

        // --- La ventanilla POSIX completa (cap. 38) ----------------------
        25 => sys_fcntl(a0, a1, a2),
        29 => sys_ioctl(a0, a1, a2),
        36 => sys_two_path(tag::SYMLINK, a1, a2, u64::MAX, a0), // symlinkat
        37 => sys_two_path(tag::LINK, a0, a1, a2, frame.x[3]), // linkat
        38 | 276 => sys_two_path(tag::RENAME, a0, a1, a2, frame.x[3]), // renameat(2)
        78 => sys_readlink(a0, a1, a2, frame.x[3]), // readlinkat, ya de verdad
        46 => fd_ctl(a0, 2, a1),                // ftruncate
        67 => sys_pio(a0, a1, a2 as usize, frame.x[3], false), // pread64
        68 => sys_pio(a0, a1, a2 as usize, frame.x[3], true),  // pwrite64
        101 => sys_nanosleep(a0),               // nanosleep(req, rem)
        115 => sys_nanosleep(a2),               // clock_nanosleep (relativo)
        160 => sys_uname(a0),
        43 => sys_statfs(a1),                   // statfs(ruta, buf)
        44 => sys_statfs(a1),                   // fstatfs(fd, buf)
        81 | 82 | 83 => 0, // sync/fsync/fdatasync: la escritura ya es síncrona
        88 => sys_utimensat(a0, a1, a2), // utimensat: por fin de verdad (cap. 42)
        52 | 53 | 54 | 55 => 0, // fchmod/fchmodat/fchownat/fchown: decorativos
        158 => 0, // getgroups: sin grupos suplementarios
        // setpgid / getpgid (cap. 43): política del PEA, como todo lo
        // que sea parentesco. El cimiento del kill por grupos.
        154 => {
            let mut m = Message::new(tag::PGID);
            m.data[0] = 0;
            m.data[1] = a0;
            m.data[2] = a1;
            pea_rpc(m).data[0] as i64
        }
        155 => {
            let mut m = Message::new(tag::PGID);
            m.data[0] = 1;
            m.data[1] = a0;
            pea_rpc(m).data[0] as i64
        }
        233 => 0, // madvise: gracias por el consejo
        227 => 0, // msync: la página compartida vive en RAM (cap. 43)
        216 => ENOSYS, // mremap: musl sabe vivir sin él (malloc+copy)

        // --- lo que bash pregunta antes de dar el prompt ------------------
        // get[e]uid / get[e]gid: en K OS no hay usuarios; todos somos root.
        174 | 175 | 176 | 177 => 0,
        // pselect6: readline espera el teclado con esto. Contestamos "hay
        // 1 fd listo" sin tocar los sets: el read() siguiente bloquea en el
        // tty cocinado, que es exactamente la semántica que ya teníamos.
        // (Un `read -t` de bash no expirará nunca: confesado en el libro.)
        72 => 1,
        // getsockname / getpeername: bash pregunta si stdin es un socket
        // de red — herencia de cuando los shells llegaban por rsh. No lo es.
        204 | 205 => -88, // ENOTSOCK
        // futex (cap. 43): sin hilos, pero el arnés de LTP sincroniza
        // PROCESOS con futex sobre su página MAP_SHARED (checkpoints).
        // WAIT = reloj de arena releyendo la palabra; WAKE = nada que
        // hacer, los durmientes sondean. Un wake sin cambio de valor se
        // pierde — confesado: para checkpoints, el valor SIEMPRE cambia.
        98 => sys_futex(a0, a1 & 0x7f, a2, frame.x[3]),

        // --- lo que coreutils pregunta por cortesía (cap. 40) ------------
        167 => 0,      // prctl: PR_SET_DUMPABLE y compañía — asentimos
        223 => 0,      // fadvise64: gracias por la pista de lectura
        291 => ENOSYS, // statx: que gnulib use el stat de toda la vida
        8..=13 => -95, // *xattr: EOPNOTSUPP — aquí no hay atributos extendidos
        71 | 285 => ENOSYS, // sendfile / copy_file_range: cp sabe copiar solo
        50 => fd_ctl(a0, 4, 0), // fchdir: el VFS recuerda la ruta del fd
        165 => {
            // getrusage: nadie ha gastado nada (144 bytes de ceros).
            if a1 != 0 {
                copy_to_user(a1, &[0u8; 144]);
            }
            0
        }
        163 | 261 => {
            // getrlimit / prlimit64 (cap. 37→43): dos límites dejaron de
            // ser mentira. NOFILE dice 16 — el tamaño REAL de la tabla
            // del VFS; el infinito de antes empujó a creat05 a hacer
            // malloc(8 GB) "para sus descriptores". STACK dice los
            // 512 KB de verdad (cap. 40). El resto sigue en infinito.
            let (res, oldp) = if n == 163 {
                (a0, a1)
            } else {
                (a1, frame.x[3])
            };
            if oldp != 0 {
                let v: u64 = match res {
                    7 => 16,      // RLIMIT_NOFILE: NFD del VFS
                    3 => 524288,  // RLIMIT_STACK: 128 páginas (cap. 40)
                    _ => u64::MAX,
                };
                let mut b = [0u8; 16];
                b[0..8].copy_from_slice(&v.to_le_bytes());
                b[8..16].copy_from_slice(&v.to_le_bytes());
                copy_to_user(oldp, &b);
            }
            0
        }
        // kill: pid > 0 directo; pid 0 = mi grupo; pid < 0 = el grupo
        // |pid| (cap. 43). El barrido grupal es política del PEA.
        129 if (a0 as i64) <= 0 => {
            let mut m = Message::new(tag::KILL_GROUP);
            m.data[0] = (-(a0 as i64)) as u64;
            m.data[1] = a1;
            let r = pea_rpc(m).data[0] as i64;
            if r > 0 { 0 } else { r }
        }
        129 | 130 => crate::signal::sys_kill(a0, a1), // kill / tkill
        131 => crate::signal::sys_kill(a1, a2),       // tgkill(tgid, tid, sig)
        134 => crate::signal::sys_sigaction(a0, a1, a2), // rt_sigaction
        // rt_sigprocmask de verdad (cap. 42): fue `=> 0` durante veinte
        // capítulos, hasta que el runtest de libc-test necesitó bloquear
        // SIGCHLD en serio. Su stub del carril rápido queda desalojado —
        // segunda ejecución de la doctrina del cap. 38.
        135 => crate::signal::sys_sigprocmask(a0, a1, a2),
        132 => crate::signal::sys_sigaltstack(a0, a1), // sigaltstack
        133 => crate::signal::sys_sigsuspend(a0),     // rt_sigsuspend
        136 => crate::signal::sys_sigpending(a0),     // rt_sigpending
        137 => crate::signal::sys_sigtimedwait(a0, a1, a2), // rt_sigtimedwait
        164 => 0, // setrlimit: aquí no hay límites que poner (cap. 40: get)
        103 => sys_setitimer(a0, a1, a2), // el motor de alarm()
        102 => sys_setitimer(a0, 0, a1),  // getitimer: new_va=0 = solo consulta
        114 => 0, // clock_getres: "1 ns" (nadie mira el buffer dos veces)
        45 => sys_truncate(a0, a1), // truncate por ruta: abrir, truncar, cerrar
        73 => sys_ppoll(a0, a1, a2), // ppoll — y pause(), que musl teje con él
        123 => {
            // sched_getaffinity: cuatro cores desde el cap. 19. Lo pregunta
            // sysconf(_SC_NPROCESSORS_ONLN) — nproc dice "4" gracias a esto.
            if a2 != 0 {
                copy_to_user(a2, &0xfu64.to_le_bytes());
            }
            8
        }
        124 => 0, // sched_yield: el tick ya reparte; ceder es asentir
        153 => {
            // times: tiempos de CPU por proceso no se contabilizan (ceros),
            // pero el retorno — ticks de pared — es de verdad.
            if a0 != 0 {
                copy_to_user(a0, &[0u8; 32]);
            }
            let cnt = crate::cpu::read_sysreg!(cntpct_el0);
            let frq = crate::cpu::read_sysreg!(cntfrq_el0).max(1);
            (cnt / (frq / 100)) as i64 // ticks a 100 Hz
        }
        156 | 157 => task::current_id() as i64, // getsid / setsid: sesión = uno mismo
        139 => crate::signal::sys_sigreturn(frame),   // rt_sigreturn
        SYS_MPROTECT => 0, // los permisos ya son razonables
        SYS_MUNMAP => 0, // de momento, fugar es un plan válido
        SYS_BRK => sys_brk(a0),
        SYS_MMAP => sys_mmap(a0, a1, frame.x[3], frame.x[4] as i64),
        _ => {
            println!(
                "[kernel] syscall Linux no implementada: {} ({}) del agente {}",
                n,
                name(n),
                task::current_id()
            );
            ENOSYS
        }
    }
}

/// Avisos de defunción: al PEA (zombies y waits) y al VFS (cerrar los
/// descriptores del muerto — sin esto, una tubería jamás daría EOF).
/// Lo usan el exit() normal y la pena capital por fault.
pub fn notify_exit(code: u64) {
    notify_exit_sig(code, 0)
}

/// La variante con causa (cap. 42): `sig` != 0 = "murió por esa señal".
/// El PEA la guarda y wait4 fabrica un wstatus con WIFSIGNALED de
/// verdad — hasta ahora toda muerte parecía un exit(128+sig) educado.
pub fn notify_exit_sig(code: u64, sig: u64) {
    // _raw: los avisos póstumos no pueden "interrumpirse por señal" —
    // precisamente estamos muriendo, quizá POR una señal.
    let mut msg = Message::new(tag::PROC_EXIT);
    msg.data[0] = code;
    msg.data[1] = sig;
    let _ = ipc::ksend_raw(agents::PEA as usize, msg);
    let _ = ipc::ksend_raw(agents::VFS as usize, Message::new(tag::FD_EXIT));
}

/// Versiones públicas de las copias usuario⇄kernel (las usa signal.rs).
pub fn copy_from_user_pub(va: u64, buf: &mut [u8]) -> bool {
    copy_from_user(va, buf)
}
pub fn copy_to_user_pub(va: u64, data: &[u8]) {
    copy_to_user(va, data)
}

/// Lee bytes del espacio del agente actual.
fn copy_from_user(va: u64, buf: &mut [u8]) -> bool {
    let cur = task::current_id();
    let table = task::agents();
    let Some(asp) = table[cur].as_mut().and_then(|a| a.aspace.as_mut()) else {
        return false;
    };
    asp.read(va, buf)
}

/// Umbral del camino "grande": por debajo, el confeti de 32 bytes está
/// bien; por encima, compensa montar un grant (cap. 15).
const BIG: usize = 256;

/// Intenta un write grande vía grant. Devuelve Some(bytes o error fatal)
/// o None si hay que caer al camino pequeño (p. ej. la consola).
fn try_write_big(fd: u64, buf: u64, len: usize) -> Option<i64> {
    let cur = task::current_id();
    let gid = crate::grant::kgrant(cur, agents::VFS, buf, len as u64, false);
    if gid < 0 {
        return None;
    }
    let mut msg = Message::new(tag::WRITE_BIG);
    msg.data[0] = fd;
    msg.data[1] = len as u64;
    msg.data[2] = gid as u64;
    let r = vfs_rpc(msg);
    crate::grant::krevoke(cur, gid as usize);
    match r.data[0] as i64 {
        ENOSYS => None, // este fd no habla "grande" (la consola)
        n => Some(n),
    }
}

/// write(fd, buf, len) → mensajes WRITE al VFS, en trozos de 32 bytes —
/// o, desde el cap. 15, por grant cuando el tramo es grande.
fn sys_write(fd: u64, buf: u64, len: usize) -> i64 {
    let r = sys_write_inner(fd, buf, len);
    if r == -32 {
        // EPIPE lleva compañera: SIGPIPE. El que escribe a una tubería
        // sin lectores muere en silencio (cap. 40), como en UNIX de toda
        // la vida — `yes | head -2` termina sin protestar.
        let _ = crate::signal::post_current(13);
    }
    r
}

fn sys_write_inner(fd: u64, buf: u64, len: usize) -> i64 {
    let mut written = 0usize;
    let mut small_only = false; // la consola dijo "no": no insistir
    while written < len {
        if !small_only && len - written >= BIG {
            match try_write_big(fd, buf + written as u64, len - written) {
                Some(n) if n > 0 => {
                    written += n as usize;
                    continue;
                }
                // Tubería llena: un trozo pequeño (que aparca hasta que
                // haya sitio) y volvemos a intentar en grande.
                Some(-11) => {}
                Some(e) if e < 0 => return e,
                Some(_) => break,
                None => small_only = true, // al camino pequeño
            }
        }
        let chunk_len = (len - written).min(32);
        let mut chunk = [0u8; 32];
        if !copy_from_user(buf + written as u64, &mut chunk[..chunk_len]) {
            return EFAULT;
        }
        let mut msg = Message::new(tag::WRITE);
        msg.data[0] = fd;
        msg.put_bytes(&chunk[..chunk_len]);
        let reply = vfs_rpc(msg);
        let result = reply.data[0] as i64;
        if reply.tag != tag::WRITE_R || result < 0 {
            // Error — o EINTR de la danza de cancelación. Si ya hubo
            // bytes, escritura PARCIAL (POSIX manda); si no, el error.
            if written > 0 {
                return written as i64;
            }
            return if result < 0 { result } else { EFAULT };
        }
        written += chunk_len;
    }
    written as i64
}

/// writev(fd, iov, iovcnt): la syscall favorita de stdio.
fn sys_writev(fd: u64, iov: u64, iovcnt: usize) -> i64 {
    let mut total: i64 = 0;
    for i in 0..iovcnt.min(64) {
        let mut raw = [0u8; 16];
        if !copy_from_user(iov + (i as u64) * 16, &mut raw) {
            return EFAULT;
        }
        let base = u64::from_le_bytes(raw[..8].try_into().unwrap());
        let len = u64::from_le_bytes(raw[8..].try_into().unwrap()) as usize;
        if len == 0 {
            continue;
        }
        let r = sys_write(fd, base, len);
        if r < 0 {
            return r;
        }
        total += r;
    }
    total
}

/// readv(65): el gemelo de lectura. El stdio de musl lee TODO por aquí
/// (fread → readv con dos iovecs), así que sin esto binutils entero se
/// queda mudo — el cap. 37 lo descubrió a gritos.
fn sys_readv(fd: u64, iov: u64, iovcnt: usize) -> i64 {
    let mut total: i64 = 0;
    for i in 0..iovcnt.min(64) {
        let mut raw = [0u8; 16];
        if !copy_from_user(iov + (i as u64) * 16, &mut raw) {
            return EFAULT;
        }
        let base = u64::from_le_bytes(raw[..8].try_into().unwrap());
        let len = u64::from_le_bytes(raw[8..].try_into().unwrap()) as usize;
        if len == 0 {
            continue;
        }
        let r = sys_read(fd, base, len);
        if r < 0 {
            return if total > 0 { total } else { r };
        }
        total += r;
        if (r as usize) < len {
            break; // lectura corta: no insistir con el siguiente iovec
        }
    }
    total
}

/// Escribe bytes en el espacio del agente actual.
fn copy_to_user(va: u64, data: &[u8]) {
    let cur = task::current_id();
    let table = task::agents();
    if let Some(asp) = table[cur].as_mut().and_then(|a| a.aspace.as_mut()) {
        asp.write(va, data);
    }
}

/// Lee la cadena NUL-terminada de `va` (máx 31 bytes, byte a byte: una
/// ruta puede acabar justo al borde de una página sin mapear).
fn read_cstr(va: u64) -> Result<([u8; 32], usize), i64> {
    let mut buf = [0u8; 32];
    for i in 0..32 {
        let mut b = [0u8; 1];
        if !copy_from_user(va + i as u64, &mut b) {
            return Err(EFAULT);
        }
        if b[0] == 0 {
            return Ok((buf, i));
        }
        buf[i] = b[0];
    }
    Err(ENAMETOOLONG)
}

/// RPC con el VFS en nombre del agente actual. Interrumpible: si una
/// señal nos reclama a mitad de la espera, se cancela limpiamente.
fn vfs_rpc(msg: Message) -> Message {
    let r = ipc::ksend(agents::VFS as usize, msg);
    if r < 0 {
        let mut m = Message::new(0);
        m.data[0] = r as u64;
        return m;
    }
    let reply = ipc::krecv(agents::VFS as u64);
    if reply.tag == kos_abi::TAG_INTR {
        return rpc_abort(agents::VFS as usize);
    }
    reply
}

/// La danza de cancelación (cap. 20). Una señal nos sacó de la espera,
/// pero la petición sigue VIVA en el servidor (quizá aparcada). Se le
/// manda RPC_ABORT y se drena hasta su acuse: por el FIFO del buzón,
/// todo lo que llegue antes es la réplica rancia de la petición
/// interrumpida. Y el giro elegante: si esa réplica llegó, la operación
/// YA SE HIZO — se devuelve como si nada, y la señal espera su turno al
/// salir del trap. Solo si no hay réplica se reporta -EINTR.
fn rpc_abort(server: usize) -> Message {
    let mut synthetic = Message::new(0);
    synthetic.data[0] = EINTR as u64;
    if ipc::ksend_raw(server, Message::new(tag::RPC_ABORT)) < 0 {
        return synthetic;
    }
    let mut stale: Option<Message> = None;
    loop {
        let r = ipc::krecv_raw(server as u64);
        if r.tag == tag::RPC_ABORT_R {
            return stale.unwrap_or(synthetic);
        }
        stale = Some(r);
    }
}

/// openat(dirfd, path, flags): la ruta viaja tal cual — absoluta o
/// relativa, el cwd lo conoce el VFS (cap. 16), no nosotros. Los flags
/// (O_CREAT, O_TRUNC) viajan en data[0] desde el cap. 21.
fn sys_openat(dirfd: u64, path_va: u64, flags: u64) -> i64 {
    let (buf, len) = match read_cstr(path_va) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let mut msg = Message::new(tag::OPEN);
    msg.data[0] = flags;
    msg.corr = dirfd_corr(dirfd);
    msg.put_bytes(&buf[..len]);
    let r = vfs_rpc(msg);
    r.data[0] as i64
}

/// lseek(fd, off, whence): el cursor vive en el VFS; solo traducimos.
fn sys_lseek(fd: u64, off: u64, whence: u64) -> i64 {
    let mut msg = Message::new(tag::SEEK);
    msg.data[0] = fd;
    msg.data[1] = off;
    msg.data[2] = whence;
    vfs_rpc(msg).data[0] as i64
}

/// mkdirat/unlinkat: una ruta y un verbo; el VFS hace el resto (cap. 26).
fn sys_path_op(dirfd: u64, path_va: u64, op: u32, flag: u64) -> i64 {
    let (buf, len) = match read_cstr(path_va) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let mut msg = Message::new(op);
    msg.data[0] = flag;
    msg.corr = dirfd_corr(dirfd);
    msg.put_bytes(&buf[..len]);
    vfs_rpc(msg).data[0] as i64
}

/// chdir(path): el VFS verifica y recuerda.
fn sys_chdir(path_va: u64) -> i64 {
    let (buf, len) = match read_cstr(path_va) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let mut msg = Message::new(tag::CHDIR);
    msg.put_bytes(&buf[..len]);
    vfs_rpc(msg).data[0] as i64
}

/// getcwd(buf, size): Linux devuelve la longitud (NUL incluido).
fn sys_getcwd(buf: u64, size: u64) -> i64 {
    let r = vfs_rpc(Message::new(tag::GETCWD));
    let mut bytes = [0u8; 32];
    let n = r.get_bytes(&mut bytes);
    if (n as u64) + 1 > size {
        return -34; // -ERANGE
    }
    copy_to_user(buf, &bytes[..n]);
    copy_to_user(buf + n as u64, &[0]);
    (n + 1) as i64
}

fn sys_close(fd: u64) -> i64 {
    let mut msg = Message::new(tag::CLOSE);
    msg.data[0] = fd;
    vfs_rpc(msg).data[0] as i64
}

// --- La ventanilla POSIX completa (cap. 38) ------------------------------

/// La familia *at() (cap. 40): el dirfd viaja al VFS en el corr del
/// mensaje, como fd+1 (0 = AT_FDCWD = "usa el cwd"). musl pasa el int
/// de 32 bits; los 32 altos del registro no son de fiar.
fn dirfd_corr(fd: u64) -> u64 {
    let d = fd as u32 as i32;
    if d < 0 {
        0 // AT_FDCWD (-100) y cualquier otra cosa negativa
    } else {
        d as u64 + 1
    }
}

/// Control de fd en el VFS: F_GETFL (op 0), F_SETFL (1), ftruncate (2),
/// y "¿qué clase de fd eres?" (3). Una sola ventanilla para todo.
fn fd_ctl(fd: u64, op: u64, arg: u64) -> i64 {
    fd_ctl2(fd, op, arg, 0)
}

fn fd_ctl2(fd: u64, op: u64, arg: u64, arg2: u64) -> i64 {
    let mut msg = Message::new(tag::FD_CTL);
    msg.data[0] = fd;
    msg.data[1] = op;
    msg.data[2] = arg;
    msg.data[3] = arg2;
    vfs_rpc(msg).data[0] as i64
}

/// Segundos UNIX ahora mismo: PL031 del arranque + uptime (cap. 40/42).
fn epoch_now() -> u64 {
    let cnt = crate::cpu::read_sysreg!(cntpct_el0);
    let frq = crate::cpu::read_sysreg!(cntfrq_el0).max(1);
    RTC_EPOCH.load(core::sync::atomic::Ordering::Relaxed) + cnt / frq
}

/// utimensat(dirfd, ruta, times[2], flags) — cap. 42. times NULL = ahora;
/// UTIME_NOW (nsec 0x3fffffff) = ahora; UTIME_OMIT (0x3ffffffe) = no tocar
/// (viaja como u64::MAX). Ruta NULL = futimens(dirfd como fd).
fn sys_utimensat(dirfd: u64, path_va: u64, times_va: u64) -> i64 {
    let (mut atime, mut mtime) = (epoch_now(), epoch_now());
    if times_va != 0 {
        let mut ts = [0u8; 32];
        if !copy_from_user(times_va, &mut ts) {
            return EFAULT;
        }
        let leer = |off: usize| -> u64 {
            let sec = u64::from_le_bytes(ts[off..off + 8].try_into().unwrap());
            let nsec = u64::from_le_bytes(ts[off + 8..off + 16].try_into().unwrap());
            match nsec {
                0x3fffffff => epoch_now(), // UTIME_NOW
                0x3ffffffe => u64::MAX,    // UTIME_OMIT
                _ => sec,
            }
        };
        atime = leer(0);
        mtime = leer(16);
    }
    if path_va == 0 {
        // futimens(fd): directo al archivo abierto, sin ruta.
        return fd_ctl2(dirfd, 7, atime, mtime);
    }
    let (pb, pl) = match read_cstr(path_va) {
        Ok(v) => v,
        Err(e) => return e,
    };
    // Mismo protocolo que las ops de dos rutas: PATH_ARG y después el verbo.
    let mut pa = Message::new(tag::PATH_ARG);
    pa.corr = dirfd_corr(dirfd);
    pa.put_bytes(&pb[..pl]);
    let _ = vfs_rpc(pa);
    let mut msg = Message::new(tag::UTIME);
    msg.data[0] = atime;
    msg.data[1] = mtime;
    vfs_rpc(msg).data[0] as i64
}

/// fcntl de verdad. La lección del cap. 38: BFD pregunta F_GETFL antes de
/// escribir un archive, y si le mientes con un 0 (O_RDONLY), `ar` muere
/// con "invalid operation" sin tocar el disco.
fn sys_fcntl(fd: u64, cmd: u64, arg: u64) -> i64 {
    match cmd {
        0 | 1030 => sys_dup3(fd, u64::MAX), // F_DUPFD(_CLOEXEC): el más bajo libre
        1 | 2 => 0,                         // F_GETFD/F_SETFD: CLOEXEC decorativo
        3 => fd_ctl(fd, 0, 0),              // F_GETFL: la verdad del VFS
        4 => fd_ctl(fd, 1, arg),            // F_SETFL
        // Locks consultivos (cap. 42). struct flock: l_type en +0
        // (0 RDLCK, 1 WRLCK, 2 UNLCK), l_pid en +24. El VFS concede el
        // archivo entero — los rangos de bytes quedan confesados.
        5 => {
            // F_GETLK: ¿chocaría mi lock? El VFS contesta tipo<<32|pid.
            let mut fl = [0u8; 32];
            if !copy_from_user(arg, &mut fl) {
                return EFAULT;
            }
            let want = u16::from_le_bytes(fl[0..2].try_into().unwrap()) as u64;
            let r = fd_ctl(fd, 6, want);
            if r < 0 {
                return r;
            }
            if r == 0 {
                fl[0..2].copy_from_slice(&2u16.to_le_bytes()); // F_UNLCK: libre
            } else {
                let tipo: u16 = if (r >> 32) == 2 { 1 } else { 0 };
                fl[0..2].copy_from_slice(&tipo.to_le_bytes());
                fl[24..28].copy_from_slice(&((r & 0xffff_ffff) as u32).to_le_bytes());
            }
            copy_to_user(arg, &fl);
            0
        }
        6 | 7 => {
            // F_SETLK / F_SETLKW: poner o quitar. La variante W espera
            // con el reloj de arena de bolsillo (20 ms por vuelta).
            let mut fl = [0u8; 2];
            if !copy_from_user(arg, &mut fl) {
                return EFAULT;
            }
            let tipo = u16::from_le_bytes(fl) as u64;
            loop {
                let r = fd_ctl(fd, 5, tipo);
                if r != -11 || cmd == 6 {
                    return r;
                }
                task::sys_timer_set(20);
                let m = ipc::krecv(kos_abi::ANY);
                if m.tag == kos_abi::TAG_INTR {
                    task::sys_timer_set(0);
                    return EINTR;
                }
            }
        }
        _ => -22, // EINVAL: lo demás, cuando alguien lo pida
    }
}

/// ioctl honesto: solo la consola es una terminal. A los archivos se les
/// contesta -ENOTTY — y con eso isatty() por fin dice la verdad, musl
/// elige bien sus buffers, y `ls | wc` deja de creerse en una pantalla.
fn sys_ioctl(fd: u64, cmd: u64, argp: u64) -> i64 {
    match fd_ctl(fd, 3, 0) {
        0 => {}                 // consola: seguimos
        k if k < 0 => return k, // fd inválido
        _ => return -25,        // ENOTTY: archivos, directorios, tuberías
    }
    const TIOCGWINSZ: u64 = 0x5413;
    const TCGETS: u64 = 0x5401;
    const TIOCGPGRP: u64 = 0x540f;
    const TIOCSPGRP: u64 = 0x5410;
    // El grupo de primer plano de la consola (cap. 44). 0 = nadie lo ha
    // reclamado: entonces se contesta el pgid del que pregunta — "sí,
    // tú eres el primer plano" — y bash sale de su bucle de SIGTTIN.
    // La mentira del TIOCGPGRP-sin-rellenar era inofensiva mientras
    // kill(-pgrp) fallaba; cuando los grupos se volvieron verdad, bash
    // se auto-enviaba SIGTTIN para siempre. Dos verdades a medias
    // tampoco hacen una entera.
    static FG_PGRP: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
    if cmd == TIOCGPGRP && argp != 0 {
        let fg = FG_PGRP.load(core::sync::atomic::Ordering::Relaxed);
        let pg = if fg != 0 {
            fg
        } else {
            let mut m = Message::new(tag::PGID);
            m.data[0] = 1;
            m.data[1] = 0;
            pea_rpc(m).data[0]
        };
        copy_to_user(argp, &(pg as u32).to_le_bytes());
        return 0;
    }
    if cmd == TIOCSPGRP && argp != 0 {
        let mut b = [0u8; 4];
        if copy_from_user(argp, &mut b) {
            FG_PGRP.store(u32::from_le_bytes(b) as u64, core::sync::atomic::Ordering::Relaxed);
        }
        return 0;
    }
    if cmd == TIOCGWINSZ && argp != 0 {
        // struct winsize {row, col, xpixel, ypixel}: la 80×24 de toda la vida.
        let ws: [u8; 8] = [24, 0, 80, 0, 0, 0, 0, 0];
        copy_to_user(argp, &ws);
    }
    if cmd == TCGETS && argp != 0 {
        // tcgetattr: el termios de un tty cocinado, siempre el mismo.
        // Antes devolvíamos 0 sin rellenar nada y readline leía la basura
        // del stack del llamante — teatro no determinista. Ahora el teatro
        // tiene guion: ICRNL, OPOST|ONLCR, CS8, ICANON|ECHO|ISIG. Los
        // TCSETS* siguen contestando 0 sin cambiar nada: el agente tty
        // no sabe (aún) salir del modo cocinado. Ejercicio del libro.
        let mut tio = [0u8; 36]; // struct termios del kernel: 4 flags + línea + 19 cc
        tio[0..4].copy_from_slice(&0x0100u32.to_le_bytes()); // c_iflag ICRNL
        tio[4..8].copy_from_slice(&0x0005u32.to_le_bytes()); // c_oflag OPOST|ONLCR
        tio[8..12].copy_from_slice(&0x00bfu32.to_le_bytes()); // c_cflag B38400|CS8|CREAD
        tio[12..16].copy_from_slice(&0x003bu32.to_le_bytes()); // c_lflag ISIG|ICANON|ECHO|ECHOE|ECHOK
        tio[17] = 3; // VINTR = Ctrl-C
        tio[19] = 127; // VERASE
        tio[21] = 4; // VEOF = Ctrl-D
        tio[23] = 1; // VMIN
        copy_to_user(argp, &tio);
    }
    0
}

/// Las syscalls de dos rutas (rename, link, symlink) no caben en un
/// mensaje de 64 bytes: la primera ruta viaja en un PATH_ARG previo y el
/// VFS la guarda por dueño; el verbo llega después con la segunda.
fn sys_two_path(op: u32, first_dirfd: u64, first_va: u64, second_dirfd: u64, second_va: u64) -> i64 {
    let (fb, fl) = match read_cstr(first_va) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let (sb, sl) = match read_cstr(second_va) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let mut stash = Message::new(tag::PATH_ARG);
    stash.corr = dirfd_corr(first_dirfd); // cada ruta con su dirfd (cap. 40)
    stash.put_bytes(&fb[..fl]);
    let r = vfs_rpc(stash);
    if (r.data[0] as i64) < 0 {
        return r.data[0] as i64;
    }
    let mut verb = Message::new(op);
    verb.corr = dirfd_corr(second_dirfd);
    verb.put_bytes(&sb[..sl]);
    vfs_rpc(verb).data[0] as i64
}

/// readlinkat: la respuesta del VFS trae el destino inline (≤32 bytes,
/// el mismo límite que las rutas de toda la casa). POSIX dice que NO se
/// añade NUL y se devuelve la longitud copiada.
fn sys_readlink(dirfd: u64, path_va: u64, buf: u64, size: u64) -> i64 {
    let (pb, pl) = match read_cstr(path_va) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let mut msg = Message::new(tag::READLINK);
    msg.corr = dirfd_corr(dirfd);
    msg.put_bytes(&pb[..pl]);
    let r = vfs_rpc(msg);
    let n = r.data[0] as i64;
    if n < 0 {
        return n;
    }
    let mut target = [0u8; 32];
    let tn = r.get_bytes(&mut target);
    let cnt = tn.min(size as usize);
    copy_to_user(buf, &target[..cnt]);
    cnt as i64
}

/// pread/pwrite: malabares con el cursor. Guardar, mover, operar,
/// devolver. Tres RPCs de más, cero estructuras nuevas — y es correcto
/// porque cada proceso POSIX es monohilo en esta casa.
fn sys_pio(fd: u64, buf: u64, count: usize, off: u64, write: bool) -> i64 {
    let cur = sys_lseek(fd, 0, 1); // SEEK_CUR: ¿dónde estaba?
    if cur < 0 {
        return cur;
    }
    let r = sys_lseek(fd, off, 0);
    if r < 0 {
        return r;
    }
    let n = if write {
        sys_write(fd, buf, count)
    } else {
        sys_read(fd, buf, count)
    };
    sys_lseek(fd, cur as u64, 0);
    n
}

/// nanosleep de verdad: el timer del kernel (cap. 27) ya sabe despertar
/// agentes; solo había que prestárselo a los procesos POSIX. Una señal
/// interrumpe la siesta con EINTR, como manda el estándar.
/// setitimer / getitimer (cap. 42): solo ITIMER_REAL — el que mueve
/// alarm(), el perro guardián de medio POSIX (y del arnés de LTP).
/// struct itimerval = { interval: timeval, value: timeval }, 32 bytes.
/// Con new_va == 0 es una consulta pura (getitimer).
fn sys_setitimer(which: u64, new_va: u64, old_va: u64) -> i64 {
    if which != 0 {
        // ITIMER_VIRTUAL/PROF miden tiempo de CPU consumido; aquí nadie
        // contabiliza CPU por proceso (getrusage dice ceros). ENOSYS
        // honesto antes que un timer que jamás venza.
        return ENOSYS;
    }
    let (prev_v, prev_i) = if new_va != 0 {
        let mut b = [0u8; 32];
        if !copy_from_user(new_va, &mut b) {
            return EFAULT;
        }
        let i_sec = u64::from_le_bytes(b[0..8].try_into().unwrap());
        let i_usec = u64::from_le_bytes(b[8..16].try_into().unwrap());
        let v_sec = u64::from_le_bytes(b[16..24].try_into().unwrap());
        let v_usec = u64::from_le_bytes(b[24..32].try_into().unwrap());
        let mut val_ms = v_sec.saturating_mul(1000).saturating_add(v_usec / 1000);
        if val_ms == 0 && (v_sec | v_usec) != 0 {
            val_ms = 1; // menos de 1 ms sigue siendo una alarma, no un desarme
        }
        let int_ms = i_sec.saturating_mul(1000).saturating_add(i_usec / 1000);
        task::itimer_set(val_ms, int_ms)
    } else {
        task::itimer_get()
    };
    if old_va != 0 {
        let mut b = [0u8; 32];
        b[0..8].copy_from_slice(&(prev_i / 1000).to_le_bytes());
        b[8..16].copy_from_slice(&((prev_i % 1000) * 1000).to_le_bytes());
        b[16..24].copy_from_slice(&(prev_v / 1000).to_le_bytes());
        b[24..32].copy_from_slice(&((prev_v % 1000) * 1000).to_le_bytes());
        copy_to_user(old_va, &b);
    }
    0
}

/// truncate(ruta, len): no hay verbo nuevo — es abrir, truncar y cerrar.
fn sys_truncate(path_va: u64, len: u64) -> i64 {
    let fd = sys_openat((-100i64) as u64, path_va, 1); // AT_FDCWD, O_WRONLY
    if fd < 0 {
        return fd;
    }
    let r = fd_ctl(fd as u64, 2, len);
    sys_close(fd as u64);
    r
}

/// ppoll (cap. 42): la mentira del pselect6, pero con los papeles en
/// regla. Con nfds=0 es una espera de señal pura y dura — así teje musl
/// pause() en aarch64, que no tiene syscall propia. Con fds, contestamos
/// "listo" a POLLIN/POLLOUT sin preguntar a nadie: la misma mentira
/// estable que el 72, confesada en el mismo párrafo del libro.
fn sys_ppoll(fds_va: u64, nfds: u64, ts_va: u64) -> i64 {
    if nfds == 0 {
        // pause(), o un sleep de precisión: dormir hasta señal o plazo.
        let mut remaining_ms: Option<u64> = None;
        if ts_va != 0 {
            let mut ts = [0u8; 16];
            if !copy_from_user(ts_va, &mut ts) {
                return EFAULT;
            }
            let sec = u64::from_le_bytes(ts[0..8].try_into().unwrap());
            let nsec = u64::from_le_bytes(ts[8..16].try_into().unwrap());
            remaining_ms = Some(sec.saturating_mul(1000).saturating_add(nsec / 1_000_000));
        }
        loop {
            {
                let table = task::agents();
                if let Some(a) = table[task::current_id()].as_ref() {
                    if crate::signal::pending_actionable(a) {
                        task::sys_timer_set(0);
                        return EINTR;
                    }
                }
            }
            match remaining_ms {
                Some(0) => return 0,
                Some(ref mut ms) => {
                    let paso = (*ms).min(20).max(1);
                    *ms -= paso;
                    task::sys_timer_set(paso);
                }
                None => {
                    task::sys_timer_set(20);
                }
            }
            let _ = ipc::krecv(kos_abi::ANY);
        }
    }
    // Con descriptores: POLLIN(1)|POLLOUT(4) concedidos por aclamación.
    let mut listos = 0i64;
    for i in 0..nfds.min(64) {
        let base = fds_va + i * 8;
        let mut pfd = [0u8; 8];
        if !copy_from_user(base, &mut pfd) {
            return EFAULT;
        }
        let events = u16::from_le_bytes(pfd[4..6].try_into().unwrap());
        let revents = events & 0x5; // POLLIN | POLLOUT
        pfd[6..8].copy_from_slice(&revents.to_le_bytes());
        copy_to_user(base, &pfd);
        if revents != 0 {
            listos += 1;
        }
    }
    listos
}

/// FUTEX_WAIT(0)/FUTEX_WAKE(1), versión de sondeo (cap. 43).
fn sys_futex(uaddr: u64, op: u64, val: u64, timeout_va: u64) -> i64 {
    const ETIMEDOUT: i64 = -110;
    match op {
        0 => {
            let lee = |ua: u64| -> Option<u32> {
                let mut b = [0u8; 4];
                copy_from_user(ua, &mut b).then(|| u32::from_le_bytes(b))
            };
            match lee(uaddr) {
                None => return EFAULT,
                Some(v) if v as u64 != val => return -11, // EAGAIN: ya cambió
                _ => {}
            }
            let mut remaining_ms: Option<u64> = None;
            if timeout_va != 0 {
                let mut ts = [0u8; 16];
                if !copy_from_user(timeout_va, &mut ts) {
                    return EFAULT;
                }
                let sec = u64::from_le_bytes(ts[0..8].try_into().unwrap());
                let nsec = u64::from_le_bytes(ts[8..16].try_into().unwrap());
                remaining_ms =
                    Some(sec.saturating_mul(1000).saturating_add(nsec / 1_000_000));
            }
            loop {
                match lee(uaddr) {
                    None => return EFAULT,
                    Some(v) if v as u64 != val => return 0, // alguien escribió
                    _ => {}
                }
                {
                    let table = task::agents();
                    if let Some(a) = table[task::current_id()].as_ref() {
                        if crate::signal::pending_actionable(a) {
                            task::sys_timer_set(0);
                            return EINTR;
                        }
                    }
                }
                match remaining_ms {
                    Some(0) => {
                        task::sys_timer_set(0);
                        return ETIMEDOUT;
                    }
                    Some(ref mut ms) => {
                        let paso = (*ms).min(10).max(1);
                        *ms -= paso;
                        task::sys_timer_set(paso);
                    }
                    None => {
                        task::sys_timer_set(10);
                    }
                }
                let _ = ipc::krecv(kos_abi::ANY);
            }
        }
        1 => 0, // FUTEX_WAKE: los durmientes sondean solos
        _ => ENOSYS,
    }
}

fn sys_nanosleep(req_va: u64) -> i64 {
    let mut ts = [0u8; 16];
    if !copy_from_user(req_va, &mut ts) {
        return EFAULT;
    }
    let sec = u64::from_le_bytes(ts[0..8].try_into().unwrap());
    let nsec = u64::from_le_bytes(ts[8..16].try_into().unwrap());
    let ms = sec.saturating_mul(1000).saturating_add(nsec / 1_000_000).max(1);
    task::sys_timer_set(ms);
    loop {
        let r = ipc::krecv(kos_abi::ANY);
        if r.tag == kos_abi::TAG_INTR {
            task::sys_timer_set(0); // desarmar: la señal ganó
            return EINTR;
        }
        if r.tag == kos_abi::TAG_NOTIFY && r.data[0] & kos_abi::NOTIF_TIMER != 0 {
            return 0;
        }
        // Cualquier otro mensaje no es para un proceso POSIX: se ignora.
    }
}

/// uname: coreutils pregunta, el kernel se presenta.
fn sys_uname(buf: u64) -> i64 {
    if buf == 0 {
        return EFAULT;
    }
    // struct utsname: 6 campos de 65 bytes (sysname, nodename, release,
    // version, machine, domainname). musl los quiere con NUL.
    let fields: [&[u8]; 6] = [b"Linux", b"kos", b"6.0.0-kos", b"#38", b"aarch64", b""];
    for (i, f) in fields.iter().enumerate() {
        let mut field = [0u8; 65];
        field[..f.len()].copy_from_slice(f);
        copy_to_user(buf + (i * 65) as u64, &field);
    }
    0
}

/// statfs/fstatfs: 120 bytes con números redondos pero COHERENTES —
/// el test statvfs de libc-test hace controles de cordura (bloques > 0,
/// libres ≤ totales, inodos > 0) y los ceros modestos del cap. 38 no
/// los pasaban. Cifras sintéticas y confesadas: el VFS no agrega los
/// superbloques de sus FS (ejercicio del libro).
fn sys_statfs(buf: u64) -> i64 {
    if buf == 0 {
        return EFAULT;
    }
    let mut st = [0u8; 120];
    st[0..8].copy_from_slice(&0xEF53u64.to_le_bytes()); // f_type: EXT2_SUPER_MAGIC
    st[8..16].copy_from_slice(&4096u64.to_le_bytes()); // f_bsize
    st[16..24].copy_from_slice(&131072u64.to_le_bytes()); // f_blocks (512 MB)
    st[24..32].copy_from_slice(&65536u64.to_le_bytes()); // f_bfree
    st[32..40].copy_from_slice(&65536u64.to_le_bytes()); // f_bavail
    st[40..48].copy_from_slice(&16384u64.to_le_bytes()); // f_files
    st[48..56].copy_from_slice(&8192u64.to_le_bytes()); // f_ffree
    // f_fsid son 8 bytes en +56: f_namelen vive en +64 (no en +88 —
    // ese offset fantasma venía del cap. 38 y df nunca lo delató).
    st[64..72].copy_from_slice(&32u64.to_le_bytes()); // f_namelen
    st[72..80].copy_from_slice(&4096u64.to_le_bytes()); // f_frsize
    copy_to_user(buf, &st);
    0
}

/// Intenta un read grande vía grant. None = camino pequeño.
fn try_read_big(fd: u64, buf: u64, len: usize) -> Option<i64> {
    let cur = task::current_id();
    let gid = crate::grant::kgrant(cur, agents::VFS, buf, len as u64, true);
    if gid < 0 {
        return None;
    }
    let mut msg = Message::new(tag::READ_BIG);
    msg.data[0] = fd;
    msg.data[1] = len as u64;
    msg.data[2] = gid as u64;
    let r = vfs_rpc(msg);
    crate::grant::krevoke(cur, gid as usize);
    match r.data[0] as i64 {
        ENOSYS | -11 => None, // consola, o tubería aún vacía: a aparcar
        n => Some(n),
    }
}

/// read(fd, buf, count): en trozos de 32 bytes. Para la consola (fd 0)
/// vuelve con el primer trozo — semántica de terminal. Los tramos
/// grandes van por grant (cap. 15) cuando el fd sabe servirlos.
fn sys_read(fd: u64, buf: u64, count: usize) -> i64 {
    let mut total = 0usize;
    let mut small_only = false;
    while total < count {
        let remaining = count - total;
        if !small_only && remaining >= BIG {
            match try_read_big(fd, buf + total as u64, remaining) {
                Some(n) if n > 0 => {
                    total += n as usize;
                    if (n as usize) < remaining {
                        // Trozo corto: un archivo diría EOF; una tubería,
                        // "esto es lo que había". En ambos casos, entregar.
                        break;
                    }
                    continue;
                }
                Some(0) => break, // EOF
                Some(e) => {
                    if total > 0 {
                        break; // lectura parcial antes del error/EINTR
                    }
                    return e;
                }
                None => small_only = true,
            }
        }
        let want = (count - total).min(32) as u64;
        let mut msg = Message::new(tag::READ);
        msg.data[0] = fd;
        msg.data[2] = want;
        let r = vfs_rpc(msg);
        if (r.data[0] as i64) < 0 {
            if total > 0 {
                break; // lectura parcial antes del error/EINTR
            }
            return r.data[0] as i64;
        }
        let mut bytes = [0u8; 32];
        let n = r.get_bytes(&mut bytes);
        if n == 0 {
            break; // EOF
        }
        copy_to_user(buf + total as u64, &bytes[..n]);
        total += n;
        if fd == 0 || n < want as usize || r.corr == 1 {
            // consola o flujo (corr=1: pipes): entregar lo que haya;
            // archivo: trozo corto = fin.
            break;
        }
    }
    total as i64
}

/// getdents64(fd, dirp, count): fabrica los linux_dirent64 que musl espera.
fn sys_getdents64(fd: u64, dirp: u64, count: usize) -> i64 {
    let mut off = 0usize;
    loop {
        let mut msg = Message::new(tag::READDIR);
        msg.data[0] = fd;
        let r = vfs_rpc(msg);
        if (r.data[0] as i64) < 0 {
            if off == 0 {
                return r.data[0] as i64;
            }
            break;
        }
        let mut name = [0u8; 32];
        let n = r.get_bytes(&mut name);
        if n == 0 {
            break; // no hay más entradas
        }
        // struct linux_dirent64 { u64 ino; i64 off; u16 reclen; u8 type; char name[] }
        let reclen = ((19 + n + 1) + 7) & !7;
        if off + reclen > count {
            break; // no cabe más en el buffer del usuario
        }
        let mut rec = [0u8; 64];
        rec[0..8].copy_from_slice(&1u64.to_le_bytes()); // ino ficticio
        rec[8..16].copy_from_slice(&((off + reclen) as u64).to_le_bytes());
        rec[16..18].copy_from_slice(&(reclen as u16).to_le_bytes());
        rec[18] = r.data[0] as u8; // DT_DIR=4 / DT_REG=8
        rec[19..19 + n].copy_from_slice(&name[..n]);
        copy_to_user(dirp + off as u64, &rec[..reclen]);
        off += reclen;
    }
    off as i64
}

/// Construye un struct stat (layout aarch64) con lo poco que sabemos.
fn write_stat(statbuf: u64, size: u64, mode: u64, ino: u64, dev: u64, mtime: u64, atime: u64) {
    let mut st = [0u8; 128];
    st[0..8].copy_from_slice(&dev.to_le_bytes()); // st_dev: el agente FS
    st[8..16].copy_from_slice(&ino.to_le_bytes()); // st_ino: el id del FS
    st[16..20].copy_from_slice(&(mode as u32).to_le_bytes());
    st[20..24].copy_from_slice(&1u32.to_le_bytes()); // nlink
    st[48..56].copy_from_slice(&size.to_le_bytes());
    st[56..60].copy_from_slice(&4096u32.to_le_bytes()); // blksize
    // st_blocks en sectores de 512: du suma ESTO, no st_size (cap. 40).
    st[64..72].copy_from_slice(&size.div_ceil(512).to_le_bytes());
    // atime y mtime del FS; el ctime acompaña al mtime (cap. 42) —
    // dos relojes de verdad y un acompañante honesto.
    st[72..80].copy_from_slice(&atime.to_le_bytes()); // st_atime
    st[88..96].copy_from_slice(&mtime.to_le_bytes()); // st_mtime
    st[104..112].copy_from_slice(&mtime.to_le_bytes()); // st_ctime
    copy_to_user(statbuf, &st);
}

fn sys_fstat(fd: u64, statbuf: u64) -> i64 {
    let mut msg = Message::new(tag::STAT);
    msg.data[0] = fd;
    let r = vfs_rpc(msg);
    if r.data[1] == u64::MAX {
        return r.data[0] as i64;
    }
    write_stat(statbuf, r.data[0], r.data[1], r.data[2], r.data[3], r.data[4], r.data[5]);
    0
}

fn sys_newfstatat(dirfd: u64, path_va: u64, statbuf: u64, flags: u64) -> i64 {
    // lstat (cap. 38): con AT_SYMLINK_NOFOLLOW el stat va POR RUTA y el
    // VFS no sigue el symlink final — el open de abajo lo seguiría.
    const AT_SYMLINK_NOFOLLOW: u64 = 0x100;
    if flags & AT_SYMLINK_NOFOLLOW != 0 {
        let (pb, pl) = match read_cstr(path_va) {
            Ok(v) => v,
            Err(e) => return e,
        };
        let mut msg = Message::new(tag::STAT);
        msg.corr = dirfd_corr(dirfd);
        msg.put_bytes(&pb[..pl]); // bytes presentes = stat por ruta
        msg.data[0] = 1; // 1 = nofollow
        let r = vfs_rpc(msg);
        if r.data[1] == u64::MAX {
            return r.data[0] as i64;
        }
        write_stat(statbuf, r.data[0], r.data[1], r.data[2], r.data[3], r.data[4], r.data[5]);
        return 0;
    }
    let fd = sys_openat(dirfd, path_va, 0);
    if fd < 0 {
        return fd;
    }
    let r = sys_fstat(fd as u64, statbuf);
    sys_close(fd as u64);
    r
}

fn sys_faccessat(dirfd: u64, path_va: u64) -> i64 {
    let fd = sys_openat(dirfd, path_va, 0);
    if fd < 0 {
        return fd;
    }
    sys_close(fd as u64);
    0
}

/// getrandom(278): entropía de verdad, a sorbos de 32 bytes por mensaje.
/// Sin danza de cancelación: el rng nunca aparca una petición (contesta
/// en microsegundos), así que la espera cruda y acotada basta.
fn sys_getrandom(buf: u64, len: u64) -> i64 {
    let mut done = 0u64;
    while done < len {
        let mut m = Message::new(tag::RNG_GET);
        m.data[0] = (len - done).min(32);
        if ipc::ksend_raw(agents::RNG as usize, m) < 0 {
            // Sin agente rng (arranque sin el dispositivo): que musl se
            // entere por el camino estándar.
            return if done > 0 { done as i64 } else { ENOSYS };
        }
        let r = ipc::krecv_raw(agents::RNG as u64);
        let mut bytes = [0u8; 32];
        let n = r.get_bytes(&mut bytes);
        if r.tag != tag::RNG_R || n == 0 {
            break;
        }
        copy_to_user(buf + done, &bytes[..n]);
        done += n as u64;
    }
    done as i64
}

/// 16 bytes para AT_RANDOM: del agente rng si está; si no, el timer de
/// siempre (un arranque sin -device virtio-rng-device sigue andando).
fn random_seed() -> [u8; 16] {
    let mut out = [0u8; 16];
    let mut m = Message::new(tag::RNG_GET);
    m.data[0] = 16;
    if ipc::ksend_raw(agents::RNG as usize, m) >= 0 {
        let r = ipc::krecv_raw(agents::RNG as u64);
        let mut bytes = [0u8; 32];
        if r.tag == tag::RNG_R && r.get_bytes(&mut bytes) >= 16 {
            out.copy_from_slice(&bytes[..16]);
            return out;
        }
    }
    let seed = crate::cpu::read_sysreg!(cntpct_el0);
    out[..8].copy_from_slice(&seed.to_le_bytes());
    out[8..].copy_from_slice(&(!seed).to_le_bytes());
    out
}

/// RPC con el PEA en nombre del agente actual (misma danza que el VFS).
fn pea_rpc(msg: Message) -> Message {
    let r = ipc::ksend(agents::PEA as usize, msg);
    if r < 0 {
        let mut m = Message::new(0);
        m.data[0] = r as u64;
        return m;
    }
    let reply = ipc::krecv(agents::PEA as u64);
    if reply.tag == kos_abi::TAG_INTR {
        return rpc_abort(agents::PEA as usize);
    }
    reply
}

/// fork, disfrazado de clone(SIGCHLD, 0, ...) como hace musl.
/// El funeral único (cap. 44): TODO exit pasa por aquí — el del puente
/// y el del despachador nativo (svc 93 crudo, la cicatriz del cap. 37).
/// Tres veces ya la misma doctrina: dos despachadores, una verdad. Un
/// HILO muere solo: escribe el 0 del CLEARTID (musl repunta ese puntero
/// al candado de su lista de hilos justo antes de morir — sin este 0,
/// el candado queda echado para siempre y el proceso entero se cuelga),
/// avisa al PEA para el reciclaje, y NO toca los fds: son del grupo.
pub fn exit_agent(code: u64) -> ! {
    if es_hilo() {
        let cur = task::current_id();
        let ctid = {
            let table = task::agents();
            table[cur].as_ref().map(|a| a.clear_ctid).unwrap_or(0)
        };
        if ctid != 0 {
            copy_to_user(ctid, &0u32.to_le_bytes());
        }
        let mut m = Message::new(tag::PROC_EXIT);
        m.data[0] = code;
        m.data[2] = 1; // marca: soy un hilo
        let _ = ipc::ksend_raw(agents::PEA as usize, m);
        task::exit_current();
    }
    notify_exit(code);
    task::exit_current();
}

/// ¿El agente actual es un hilo (cap. 44)?
fn es_hilo() -> bool {
    let cur = task::current_id();
    let table = task::agents();
    matches!(table[cur].as_ref(), Some(a) if a.tgid_leader != 0)
}

/// clone(CLONE_THREAD...): el nacimiento de un hilo (cap. 44).
/// args aarch64: (flags, stack, ptid, tls, ctid).
fn sys_clone_thread(
    frame: &TrapFrame,
    flags: u64,
    stack: u64,
    ptid: u64,
    tls: u64,
    ctid: u64,
) -> i64 {
    const PARENT_SETTID: u64 = 0x0010_0000;
    const CHILD_SETTID: u64 = 0x0100_0000;
    const CHILD_CLEARTID: u64 = 0x0020_0000;
    let Some(tid) = task::spawn_thread(frame, stack, tls) else {
        return -11; // EAGAIN
    };
    // Los tid que piden los flags: mismo dominio, así que copy_to_user
    // del llamador escribe donde el hilo nuevo también lo verá.
    if flags & PARENT_SETTID != 0 && ptid != 0 {
        copy_to_user(ptid, &(tid as u32).to_le_bytes());
    }
    if flags & CHILD_SETTID != 0 && ctid != 0 {
        copy_to_user(ctid, &(tid as u32).to_le_bytes());
    }
    if flags & CHILD_CLEARTID != 0 {
        let table = task::agents();
        if let Some(a) = table[tid].as_mut() {
            a.clear_ctid = ctid;
        }
    }
    // Avisos: el VFS aliasa los fds; el PEA lleva la contabilidad.
    let mut v = Message::new(tag::FD_THREAD);
    v.data[0] = tid as u64;
    let _ = ipc::ksend_raw(agents::VFS as usize, v);
    let mut p = Message::new(tag::THREAD_BORN);
    p.data[0] = tid as u64;
    p.data[1] = task::vm_leader(task::current_id()) as u64;
    let _ = ipc::ksend_raw(agents::PEA as usize, p);
    tid as i64
}

fn sys_fork(frame: &TrapFrame, child_stack: u64) -> i64 {
    let Some(child) = task::fork_current(frame, child_stack) else {
        return -11; // EAGAIN: tabla llena o sin memoria — POSIX manda
    };
    // Contarle al PEA la paternidad (asíncrono; el PEA siempre escucha).
    // _raw: el hijo YA existe — un EINTR a medias dejaría medio fork.
    let mut msg = Message::new(tag::PROC_BORN);
    msg.data[0] = child as u64;
    let _ = ipc::ksend_raw(agents::PEA as usize, msg);
    // Y al VFS: el hijo hereda los descriptores del padre. El orden está
    // garantizado por el buzón FIFO: cualquier syscall posterior del hijo
    // llegará al VFS DESPUÉS de este aviso.
    let mut msg = Message::new(tag::FD_FORK);
    msg.data[0] = child as u64;
    let _ = ipc::ksend_raw(agents::VFS as usize, msg);
    child as i64
}

/// pipe2(fds, flags): la tubería la fabrica el VFS; aquí solo se escriben
/// los dos descriptores en el array del llamador.
fn sys_pipe2(fds_va: u64) -> i64 {
    let r = vfs_rpc(Message::new(tag::PIPE));
    if (r.data[0] as i64) < 0 {
        return r.data[0] as i64;
    }
    let mut raw = [0u8; 8];
    raw[..4].copy_from_slice(&(r.data[0] as u32).to_le_bytes());
    raw[4..].copy_from_slice(&(r.data[1] as u32).to_le_bytes());
    copy_to_user(fds_va, &raw);
    0
}

/// dup(old) / dup3(old, new): política del VFS (newfd = MAX ⇒ el más bajo).
fn sys_dup3(old: u64, new: u64) -> i64 {
    let mut msg = Message::new(tag::DUP3);
    msg.data[0] = old;
    msg.data[1] = new;
    vfs_rpc(msg).data[0] as i64
}

/// Lee una cadena ≤63 bytes de la VA dada (para argv).
fn read_cstr64(va: u64) -> Option<([u8; 64], usize)> {
    let mut buf = [0u8; 64];
    for i in 0..63 {
        let mut b = [0u8; 1];
        if !copy_from_user(va + i as u64, &mut b) {
            return None;
        }
        if b[0] == 0 {
            return Some((buf, i));
        }
        buf[i] = b[0];
    }
    Some((buf, 63))
}

/// execve(path, argv, envp): la metamorfosis.
fn sys_execve(frame: &mut TrapFrame, path_va: u64, argv_va: u64) -> i64 {
    let (pbuf, plen) = match read_cstr(path_va) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let path = &pbuf[..plen];

    // argv: hasta 15 cadenas de ≤63 bytes, leídas ANTES de tocar nada.
    let mut args_buf: [([u8; 64], usize); 16] = [([0; 64], 0); 16];
    let mut argc = 0usize;
    while argc < 15 {
        let mut p = [0u8; 8];
        if !copy_from_user(argv_va + (argc as u64) * 8, &mut p) {
            break;
        }
        let ptr = u64::from_le_bytes(p);
        if ptr == 0 {
            break;
        }
        match read_cstr64(ptr) {
            Some(s) => args_buf[argc] = s,
            None => break,
        }
        argc += 1;
    }

    // Desde el cap. 32, el cargador es POLÍTICA y vive en el PEA: el
    // puente solo pide la imagen y recoge el dominio aparcado.
    let mut req = Message::new(tag::EXEC_REQ);
    req.put_bytes(path);
    let r = pea_rpc(req);
    let handle = r.data[0] as i64;
    if r.tag != tag::EXEC_R || handle < 0 {
        return if handle < 0 { handle } else { -8 }; // -ENOEXEC
    }
    let (entry, image_end) = (r.data[1], r.data[2]);
    let phdr = (r.data[3], r.data[4]); // AT_PHDR: el TLS depende de esto
    let Some(mut asp) = crate::parking::take(handle as u64) else {
        return -8;
    };
    // El mecanismo remata lo que la política no debe tocar: la sigpage.
    asp.map(
        crate::aspace::SIGPAGE_VA,
        crate::bootimg::sigpage_pa(),
        crate::aspace::Perms::UserCode,
    );

    // La pila nueva, musl-correcta.
    let mut args: [&str; 16] = [""; 16];
    for i in 0..argc {
        args[i] = core::str::from_utf8(&args_buf[i].0[..args_buf[i].1]).unwrap_or("");
    }
    // AT_RANDOM dejó de ser el timer disfrazado (cap. 33).
    let random = random_seed();
    let (stack_img, sp) =
        kernel::ustack::build(
        &args[..argc],
        // TMPDIR (cap. 40→42): /tmp es el alias corto del mismo ext2.
        // Con /disk/tmp, el tmpdir de cada test de LTP superaba los 32
        // bytes de ruta de la casa — cinco caracteres decapitaban 476
        // exámenes. Los nombres cortos también son ingeniería.
        &["TERM=vt100", "PATH=/bin", "TMPDIR=/tmp"],
        &random,
        crate::bootimg::STACK_TOP,
        phdr,
    );
    asp.write(sp, &stack_img);

    use kernel::mm::PAGE_SIZE;
    task::exec_current(frame, asp, entry, sp, (image_end + PAGE_SIZE - 1) & !(PAGE_SIZE - 1));
    0
}

/// wait4: la espera se la queda el PEA; nosotros solo traducimos.
fn sys_wait4(wstatus_va: u64) -> i64 {
    let msg = Message::new(tag::PROC_WAIT);
    let r = pea_rpc(msg);
    let pid = r.data[0] as i64;
    if pid >= 0 && wstatus_va != 0 {
        copy_to_user(wstatus_va, &(r.data[1] as u32).to_le_bytes());
    }
    pid
}

/// mmap anónimo: el malloc de musl vive de esto.
fn sys_mmap(addr: u64, len: u64, flags: u64, fd: i64) -> i64 {
    use crate::aspace::Perms;
    use kernel::mm::PAGE_SIZE;

    const MAP_SHARED_F: u64 = 0x01;
    const MAP_ANONYMOUS: u64 = 0x20;
    if len == 0 {
        return -22; // EINVAL
    }
    let size = (len + PAGE_SIZE - 1) & !(PAGE_SIZE - 1);
    // Hilos (cap. 44): el dominio, el brk y el cursor de mmap son del
    // líder — dos hilos mapeando a la vez no deben pisarse la base.
    let cur = task::vm_leader(task::current_id());
    let base = {
        let table = task::agents();
        let a = table[cur].as_mut().unwrap();
        // Ignoramos el hint salvo que no tengamos región propia.
        let base = if a.mmap_next != 0 { a.mmap_next } else { addr };
        a.mmap_next = base + size;
        if let Some(asp) = a.aspace.as_mut() {
            if !asp.alloc_map(base, size, Perms::UserData) {
                return -12; // ENOMEM: musl lo traduce y malloc devuelve NULL
            }
            // MAP_SHARED (cap. 43): el bit 56 de la PTE le dice al fork
            // que NO copie — padre e hijo comparten el marco. Es lo que
            // el arnés de LTP exige para su página de resultados.
            if flags & MAP_SHARED_F != 0 {
                asp.mark_shared(base, size);
            }
        }
        base
    };
    // mmap con archivo (cap. 43): se materializa AHORA — el contenido
    // se lee entero al mapear. No hay write-back al archivo (msync es
    // un gesto) ni páginas perezosas: la RAM es la verdad. Confesado.
    if flags & MAP_ANONYMOUS == 0 && fd >= 0 {
        let _ = sys_pio(fd as u64, base, size as usize, 0, false);
    }
    base as i64
}

/// brk(addr): el heap POSIX, versión honesta y pequeña.
fn sys_brk(addr: u64) -> i64 {
    use crate::aspace::Perms;
    use kernel::mm::PAGE_SIZE;

    let cur = task::vm_leader(task::current_id()); // el heap es del líder
    let table = task::agents();
    let a = table[cur].as_mut().unwrap();
    let old = a.brk;
    if addr == 0 || a.brk == 0 {
        return old as i64;
    }
    if addr > old {
        // Mapear las páginas nuevas [old, addr), redondeando a página.
        let start = (old + PAGE_SIZE - 1) & !(PAGE_SIZE - 1);
        let end = (addr + PAGE_SIZE - 1) & !(PAGE_SIZE - 1);
        if end > start {
            if let Some(asp) = a.aspace.as_mut() {
                if !asp.alloc_map(start, end - start, Perms::UserData) {
                    return old as i64; // brk sin cambios = ENOMEM para musl
                }
            }
        }
        a.brk = addr;
    }
    // Encoger: lo anotamos sin desmapear (honesto y suficiente).
    if addr < old {
        a.brk = addr;
    }
    a.brk as i64
}
