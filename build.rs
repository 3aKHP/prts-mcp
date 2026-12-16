fn main() {
    // The Cargo source package excludes tests/ and its loopback TLS fixtures.
    println!("cargo:rustc-check-cfg=cfg(repo_tests)");
    if std::path::Path::new("tests").is_dir() {
        println!("cargo:rustc-cfg=repo_tests");
    }

    println!("cargo:rerun-if-changed=vendor/quickjs-regexp");
    println!("cargo:rerun-if-changed=native/regexp.c");
    cc::Build::new()
        .include("vendor/quickjs-regexp")
        .file("vendor/quickjs-regexp/libregexp.c")
        .file("vendor/quickjs-regexp/libunicode.c")
        .file("native/regexp.c")
        .define("_GNU_SOURCE", None)
        .flag_if_supported("-std=c11")
        .warnings(false)
        .compile("prts_ecma_regexp");
    println!("cargo:rerun-if-changed=native/process_memory.c");
    cc::Build::new()
        .file("native/process_memory.c")
        .flag_if_supported("-std=c11")
        .compile("prts_process_memory");
}
