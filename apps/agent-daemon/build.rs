fn main() {
    // Standalone releases name their archives with Cargo's complete target triple.
    let target = std::env::var("TARGET").expect("Cargo supplies the build target");
    println!("cargo::rustc-env=METHEUS_DAEMON_TARGET={target}");
    println!("cargo::rerun-if-changed=build.rs");
}
