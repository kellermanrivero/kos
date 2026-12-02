//! Parser del formato cpio "newc" (el de los initramfs de Linux).
//!
//! Un archivo cpio es una concatenación de entradas:
//!   magic "070701" + 13 campos de 8 dígitos hex ASCII + nombre + datos,
//! con nombre y datos alineados a 4, terminada por la entrada fantasma
//! "TRAILER!!!". Tan simple que este parser cabe en una pantalla — y tan
//! puro que se testea en el host.

pub struct Entry<'a> {
    pub name: &'a str,
    pub mode: u32,
    pub data: &'a [u8],
}

impl Entry<'_> {
    pub fn is_file(&self) -> bool {
        self.mode & 0o170000 == 0o100000
    }
    pub fn is_dir(&self) -> bool {
        self.mode & 0o170000 == 0o040000
    }
}

fn hex8(b: &[u8]) -> Option<u32> {
    if b.len() < 8 {
        return None;
    }
    let s = core::str::from_utf8(&b[..8]).ok()?;
    u32::from_str_radix(s, 16).ok()
}

fn align4(x: usize) -> usize {
    (x + 3) & !3
}

/// Itera las entradas de un cpio newc. Se detiene en TRAILER!!! o ante
/// cualquier corrupción (un initramfs roto no debe tumbar el kernel).
pub fn entries(archive: &[u8]) -> impl Iterator<Item = Entry<'_>> {
    let mut off = 0usize;
    core::iter::from_fn(move || loop {
        let h = archive.get(off..off + 110)?;
        if &h[..6] != b"070701" {
            return None;
        }
        let mode = hex8(&h[14..])?;
        let filesize = hex8(&h[54..])? as usize;
        let namesize = hex8(&h[94..])? as usize;

        let name_start = off + 110;
        let name_bytes = archive.get(name_start..name_start + namesize)?;
        // namesize incluye el NUL final.
        let name = core::str::from_utf8(name_bytes.split_last()?.1).ok()?;

        let data_start = align4(name_start + namesize);
        let data = archive.get(data_start..data_start + filesize)?;
        off = align4(data_start + filesize);

        if name == "TRAILER!!!" {
            return None;
        }
        if name == "." {
            continue; // el directorio raíz no aporta nada
        }
        return Some(Entry { name, mode, data });
    })
}

/// Busca un archivo por nombre exacto (sin "./" inicial).
pub fn find<'a>(archive: &'a [u8], path: &str) -> Option<Entry<'a>> {
    entries(archive).find(|e| {
        let n = e.name.strip_prefix("./").unwrap_or(e.name);
        n == path && e.is_file()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Construye una entrada newc a mano.
    fn entry(name: &str, mode: u32, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"070701");
        // ino,mode,uid,gid,nlink,mtime,filesize,maj,min,rmaj,rmin,namesize,chk
        let fields = [
            0,
            mode,
            0,
            0,
            1,
            0,
            data.len() as u32,
            0,
            0,
            0,
            0,
            (name.len() + 1) as u32,
            0,
        ];
        for f in fields {
            out.extend_from_slice(format!("{f:08X}").as_bytes());
        }
        out.extend_from_slice(name.as_bytes());
        out.push(0);
        while out.len() % 4 != 0 {
            out.push(0);
        }
        out.extend_from_slice(data);
        while out.len() % 4 != 0 {
            out.push(0);
        }
        out
    }

    fn archive() -> Vec<u8> {
        let mut a = Vec::new();
        a.extend(entry("boot", 0o040755, b""));
        a.extend(entry("boot/tty", 0o100755, b"ELFDATA"));
        a.extend(entry("etc/motd", 0o100644, b"hola K OS\n"));
        a.extend(entry("TRAILER!!!", 0, b""));
        a
    }

    #[test]
    fn iterates_all_entries() {
        let a = archive();
        let names: Vec<_> = entries(&a).map(|e| e.name.to_string()).collect();
        assert_eq!(names, ["boot", "boot/tty", "etc/motd"]);
    }

    #[test]
    fn finds_files_with_content() {
        let a = archive();
        let e = find(&a, "etc/motd").unwrap();
        assert_eq!(e.data, b"hola K OS\n");
        assert!(find(&a, "boot").is_none(), "un directorio no es un archivo");
        assert!(find(&a, "no/existe").is_none());
    }

    #[test]
    fn survives_garbage() {
        assert_eq!(entries(b"esto no es un cpio").count(), 0);
        let mut a = archive();
        a.truncate(a.len() / 2); // cortado a la mitad
        let _ = entries(&a).count(); // no debe hacer pánico
    }
}
