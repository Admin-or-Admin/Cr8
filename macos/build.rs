/// Apple's framework for virtual machines only speaks Objective-C.
fn main() {
    println!("cargo:rerun-if-changed=src/vm.m");
    let (out, arch) = (std::env::var("OUT_DIR").unwrap(), std::env::var("CARGO_CFG_TARGET_ARCH").unwrap());
    let arch = if arch == "aarch64" { "arm64" } else { &arch };
    let run = |program: &str, args: &[&str]| assert!(std::process::Command::new(program).args(args).status().is_ok_and(|s| s.success()), "{program} failed. It comes with: xcode-select --install");
    let (object, library) = (format!("{out}/vm.o"), format!("{out}/libcr8vm.a"));
    run("clang", &["-c", "-fobjc-arc", "-O2", "-Wall", "-arch", arch, "-mmacosx-version-min=13.0", "src/vm.m", "-o", &object]);
    run("ar", &["crs", &library, &object]);
    println!("cargo:rustc-link-search=native={out}");
    println!("cargo:rustc-link-lib=static=cr8vm");
    for framework in ["CoreServices", "Foundation", "Virtualization"] {
        println!("cargo:rustc-link-lib=framework={framework}");
    }
    println!("cargo:rerun-if-changed=build.rs");
}
