// build.rs compartido (via include!) por todos los agentes del sistema:
// aplica agents/user.ld al binario.
fn main() {
    let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    println!("cargo:rustc-link-search={dir}/..");
    println!("cargo:rustc-link-arg-bins=-Tuser.ld");
    println!("cargo:rerun-if-changed={dir}/../user.ld");
}
