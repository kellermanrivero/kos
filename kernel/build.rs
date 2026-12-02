fn main() {
    // Solo aplica el linker script al compilar para la máquina real.
    let target = std::env::var("TARGET").unwrap_or_default();
    if target.starts_with("aarch64-unknown-none") {
        let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
        println!("cargo:rustc-link-search={dir}");
        println!("cargo:rustc-link-arg-bins=-Tkernel.ld");
        println!("cargo:rerun-if-changed=kernel.ld");
    }
}
