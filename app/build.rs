fn main() {
    slint_build::compile("ui/main.slint").unwrap();
    // Windows: ikona i podaci o verziji u lumo.exe
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo:rerun-if-changed=assets/lumo.rc");
        println!("cargo:rerun-if-changed=assets/lumo.ico");
        println!("cargo:rerun-if-changed=assets/lumo.manifest");
        let _ = embed_resource::compile("assets/lumo.rc", embed_resource::NONE);
    }
}
