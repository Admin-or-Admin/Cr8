/// Windows only has these DLLs after a feature is turned on, and `bd install` must run before that.
fn main() {
    if std::env::var("CARGO_CFG_WINDOWS").is_ok() {
        for dll in ["vmcompute", "computecore", "computenetwork"] {
            println!("cargo:rustc-link-arg-bin=bd=/DELAYLOAD:{dll}.dll");
        }
        println!("cargo:rustc-link-arg-bin=bd=delayimp.lib");
    }
    println!("cargo:rerun-if-changed=build.rs");
}
