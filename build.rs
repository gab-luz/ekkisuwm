//! Compiles the C compositor (csrc/) into a static library with the system C
//! compiler. No build-time crates: the project builds offline.
use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    let cc = env::var("CC").unwrap_or_else(|_| "cc".into());
    let profile = env::var("PROFILE").unwrap_or_default();
    let object = out.join("compositor.o");
    let mut args = vec!["-c", "csrc/compositor.c", "-fPIC", "-Wall", "-Wextra", "-Wno-unused-parameter", "-std=c11"];
    args.push(if profile == "release" { "-O2" } else { "-O1" });
    args.push("-g");
    let status = Command::new(&cc).args(&args).arg("-o").arg(&object).status().expect("run the C compiler");
    assert!(status.success(), "compiling csrc/compositor.c failed");
    let lib = out.join("libekkicomp.a");
    let _ = std::fs::remove_file(&lib);
    let status = Command::new("ar").arg("crs").arg(&lib).arg(&object).status().expect("run ar");
    assert!(status.success(), "ar failed");
    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-lib=static=ekkicomp");
    for lib in ["epoxy", "X11", "Xcomposite", "Xdamage", "Xfixes", "Xext", "m"] {
        println!("cargo:rustc-link-lib=dylib={lib}");
    }
    println!("cargo:rerun-if-changed=csrc/compositor.c");
    println!("cargo:rerun-if-changed=csrc/compositor.h");
    println!("cargo:rerun-if-changed=build.rs");
}
