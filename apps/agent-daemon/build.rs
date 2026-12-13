fn main() {
    // Standalone releases name their archives with Cargo's complete target triple.
    let target = std::env::var("TARGET").expect("Cargo supplies the build target");
    println!("cargo::rustc-env=METHEUS_DAEMON_TARGET={target}");
    println!("cargo::rerun-if-changed=build.rs");

    // Keep the updater's executable + recall-model archive layout unchanged.
    println!("cargo::rerun-if-env-changed=METHEUS_DAEMON_NOTICES");
    let notices = match std::env::var_os("METHEUS_DAEMON_NOTICES") {
        Some(path) => {
            let path = std::path::PathBuf::from(path);
            println!("cargo::rerun-if-changed={}", path.display());
            let text = std::fs::read_to_string(path).expect("read generated third-party notices");
            assert!(!text.trim().is_empty(), "empty third-party notices");
            text
        }
        None => "Third-party notices are unavailable in this development build.\n".to_owned(),
    };
    let out =
        std::path::PathBuf::from(std::env::var_os("OUT_DIR").expect("Cargo supplies OUT_DIR"));
    std::fs::write(out.join("notices.txt"), notices).expect("stage third-party notices");
}
