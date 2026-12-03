fn main() {
    println!("cargo::rustc-check-cfg=cfg(dsp_gen)");
    println!("cargo::rerun-if-changed=src/gen.rs");
    if std::path::Path::new("src/gen.rs").exists() {
        println!("cargo::rustc-cfg=dsp_gen");
    }
}
