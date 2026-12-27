fn main() {
    println!("cargo:rerun-if-changed=assets/undertone.res");
    let folder = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    println!("cargo:rustc-link-arg={folder}/assets/undertone.res");
}
