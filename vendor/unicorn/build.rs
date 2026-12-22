//! Builds the AArch64 target of Unicorn as a static library.

use std::env;

fn main() {
    for path in ["CMakeLists.txt", "uc.c", "list.c", "qemu", "include", "glib_compat", "msvc"] {
        println!("cargo:rerun-if-changed={path}");
    }
    let mut config = cmake::Config::new(".");
    if std::process::Command::new("ninja")
        .arg("--version")
        .output()
        .is_ok()
    {
        config.generator("Ninja");
    }
    // Interpreting guest code through an unoptimized translator is no use
    // to anyone, whatever profile the emulator is built with.
    let out = config
        .profile("Release")
        .define("BUILD_SHARED_LIBS", "OFF")
        .define("UNICORN_ARCH", "aarch64")
        .define("UNICORN_BUILD_TESTS", "OFF")
        .define("UNICORN_LEGACY_STATIC_ARCHIVE", "ON")
        .define("UNICORN_INSTALL", "ON")
        .build();
    for directory in ["lib", "lib64"] {
        println!("cargo:rustc-link-search=native={}", out.join(directory).display());
    }
    println!("cargo:rustc-link-lib=static=unicorn");
    if env::var("CARGO_CFG_TARGET_FAMILY").as_deref() == Ok("unix") {
        println!("cargo:rustc-link-lib=pthread");
        println!("cargo:rustc-link-lib=m");
    }
}
