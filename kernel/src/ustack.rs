//! Constructor de la pila inicial de un programa POSIX.
//!
//! El contrato de arranque de un binario Linux/musl es exigente: al entrar
//! a `_start`, `sp` (alineado a 16) apunta a:
//!
//!     [ argc ][ argv[0..n] ][ NULL ][ envp... ][ NULL ][ auxv pares ][ AT_NULL ]
//!
//! y más arriba viven las cadenas y los 16 bytes de AT_RANDOM. musl lee el
//! auxv en su `__init_libc`: si AT_RANDOM apunta a basura o falta
//! AT_PAGESZ, los síntomas son crípticos. Este módulo es lógica pura y se
//! testea en el host, que es donde quieres depurar esto.

use alloc::vec;
use alloc::vec::Vec;

// Claves del auxv que musl consulta.
const AT_NULL: u64 = 0;
const AT_PHDR: u64 = 3;
const AT_PHENT: u64 = 4;
const AT_PHNUM: u64 = 5;
const AT_PAGESZ: u64 = 6;
const AT_UID: u64 = 11;
const AT_EUID: u64 = 12;
const AT_GID: u64 = 13;
const AT_EGID: u64 = 14;
const AT_HWCAP: u64 = 16;
const AT_SECURE: u64 = 23;
const AT_RANDOM: u64 = 25;

/// Construye la imagen de la pila inicial.
///
/// Devuelve `(bytes, sp)`: los bytes deben copiarse en `sp..sp+len`
/// (donde `sp + len == top` redondeado), y `sp` es el puntero de pila
/// inicial del programa.
/// `phdr` = (va de los program headers, cuántos). Con va=0 se omiten.
/// Sin AT_PHDR, el musl estático no encuentra su PT_TLS y arranca con
/// el TLS a ceros: cualquier `__thread int x = 23` lee 0. Silencioso
/// durante cuarenta capítulos — hasta que libc-test preguntó (cap. 42).
pub fn build(
    args: &[&str],
    envs: &[&str],
    random: &[u8; 16],
    top: u64,
    phdr: (u64, u64),
) -> (Vec<u8>, u64) {
    // --- Zona alta: AT_RANDOM + cadenas -----------------------------------
    let mut strings: Vec<u8> = Vec::new();
    strings.extend_from_slice(random);
    let mut arg_offsets = Vec::new();
    for a in args {
        arg_offsets.push(strings.len());
        strings.extend_from_slice(a.as_bytes());
        strings.push(0);
    }
    let mut env_offsets = Vec::new();
    for e in envs {
        env_offsets.push(strings.len());
        strings.extend_from_slice(e.as_bytes());
        strings.push(0);
    }

    let strings_base = (top - strings.len() as u64) & !15;
    let random_ptr = strings_base;
    let ptr_of = |off: usize| strings_base + off as u64;

    // --- Zona baja: los vectores ------------------------------------------
    let mut auxv: Vec<(u64, u64)> = vec![
        (AT_PAGESZ, 4096),
        (AT_RANDOM, random_ptr),
        (AT_HWCAP, 0),
        (AT_UID, 0),
        (AT_EUID, 0),
        (AT_GID, 0),
        (AT_EGID, 0),
        (AT_SECURE, 0),
    ];
    if phdr.0 != 0 {
        auxv.push((AT_PHDR, phdr.0));
        auxv.push((AT_PHENT, 56)); // sizeof(Elf64_Phdr)
        auxv.push((AT_PHNUM, phdr.1));
    }

    let mut vecs: Vec<u64> = Vec::new();
    vecs.push(args.len() as u64); // argc
    for &off in &arg_offsets {
        vecs.push(ptr_of(off));
    }
    vecs.push(0); // fin de argv
    for &off in &env_offsets {
        vecs.push(ptr_of(off));
    }
    vecs.push(0); // fin de envp
    for (k, v) in auxv {
        vecs.push(k);
        vecs.push(v);
    }
    vecs.push(AT_NULL);
    vecs.push(0);

    let sp = (strings_base - (vecs.len() as u64 * 8)) & !15;

    // --- Materializar el bloque sp..top ------------------------------------
    let total = (top - sp) as usize;
    let mut image = vec![0u8; total];
    for (i, v) in vecs.iter().enumerate() {
        image[i * 8..i * 8 + 8].copy_from_slice(&v.to_le_bytes());
    }
    let s_off = (strings_base - sp) as usize;
    image[s_off..s_off + strings.len()].copy_from_slice(&strings);

    (image, sp)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOP: u64 = 0x8000_0000;

    fn read_u64(img: &[u8], sp: u64, addr: u64) -> u64 {
        let off = (addr - sp) as usize;
        u64::from_le_bytes(img[off..off + 8].try_into().unwrap())
    }

    fn read_cstr(img: &[u8], sp: u64, addr: u64) -> String {
        let off = (addr - sp) as usize;
        let end = img[off..].iter().position(|&b| b == 0).unwrap();
        String::from_utf8(img[off..off + end].to_vec()).unwrap()
    }

    #[test]
    fn layout_is_musl_correct() {
        let rand = [7u8; 16];
        let (img, sp) = build(&["/bin/hello", "mundo"], &["TERM=dumb"], &rand, TOP, (0, 0));

        assert_eq!(sp % 16, 0, "musl exige sp alineado a 16");
        assert_eq!(read_u64(&img, sp, sp), 2, "argc");
        let argv0 = read_u64(&img, sp, sp + 8);
        let argv1 = read_u64(&img, sp, sp + 16);
        assert_eq!(read_cstr(&img, sp, argv0), "/bin/hello");
        assert_eq!(read_cstr(&img, sp, argv1), "mundo");
        assert_eq!(read_u64(&img, sp, sp + 24), 0, "argv termina en NULL");
        let env0 = read_u64(&img, sp, sp + 32);
        assert_eq!(read_cstr(&img, sp, env0), "TERM=dumb");
        assert_eq!(read_u64(&img, sp, sp + 40), 0, "envp termina en NULL");

        // Recorrer el auxv hasta AT_NULL comprobando AT_RANDOM y AT_PAGESZ.
        let mut addr = sp + 48;
        let mut saw = (false, false);
        loop {
            let k = read_u64(&img, sp, addr);
            let v = read_u64(&img, sp, addr + 8);
            if k == AT_NULL {
                break;
            }
            if k == AT_PAGESZ {
                assert_eq!(v, 4096);
                saw.0 = true;
            }
            if k == AT_RANDOM {
                let off = (v - sp) as usize;
                assert_eq!(&img[off..off + 16], &rand);
                saw.1 = true;
            }
            addr += 16;
        }
        assert!(saw.0 && saw.1, "faltan AT_PAGESZ o AT_RANDOM");
        assert!(addr < TOP);
    }

    #[test]
    fn empty_args_still_valid() {
        let (img, sp) = build(&[], &[], &[0u8; 16], TOP, (0, 0));
        assert_eq!(read_u64(&img, sp, sp), 0);
        assert_eq!(read_u64(&img, sp, sp + 8), 0);
        assert_eq!(sp % 16, 0);
    }
}
