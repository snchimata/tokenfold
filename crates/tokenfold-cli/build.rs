fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    // The unoptimized command parser exceeds the default MSVC main stack even for --version.
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
        && std::env::var("OPT_LEVEL").as_deref() == Ok("0")
    {
        println!("cargo::rustc-link-arg-bin=tokenfold=/STACK:4194304");
    }
}
