fn main() {
    println!("cargo:rerun-if-changed=src/tap_shim.m");
    println!("cargo:rerun-if-changed=src/tap_shim.h");

    cc::Build::new()
        .file("src/tap_shim.m")
        .flag("-fobjc-arc")
        .flag("-mmacosx-version-min=15.0")
        .compile("aulity_tap_shim");

    println!("cargo:rustc-link-lib=framework=CoreAudio");
    println!("cargo:rustc-link-lib=framework=Foundation");
}
