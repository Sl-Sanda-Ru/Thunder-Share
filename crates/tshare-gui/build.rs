fn main() {
    println!("cargo:rerun-if-changed=windows/app.rc");
    println!("cargo:rerun-if-changed=windows/app.manifest");
    println!("cargo:rerun-if-changed=windows/app.ico");
    // Embed the application manifest (asInvoker, per-monitor DPI, long paths) into the Windows executable.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_resource::compile("windows/app.rc", embed_resource::NONE).manifest_required().expect("embed Windows manifest");
    }
}
