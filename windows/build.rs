/// Windows only has these DLLs after a feature is turned on, and `cr8 install` must run before that.
fn main() {
    if std::env::var("CARGO_CFG_WINDOWS").is_ok() {
        for dll in ["vmcompute", "computecore", "computenetwork"] {
            println!("cargo:rustc-link-arg-bin=cr8=/DELAYLOAD:{dll}.dll");
        }
        println!("cargo:rustc-link-arg-bin=cr8=delayimp.lib");
    }
    println!("cargo:rerun-if-changed=build.rs");
}
