//! Builds the in-process Swift speech engine and links the pinned sherpa-onnx libraries
//! (restored by scripts/prepare_dependencies.py). Other targets build without the engine and
//! report Read aloud as unavailable.
use std::{env, path::PathBuf, process::Command};

fn run(program: &str, args: &[&str]) -> String {
    let output = Command::new(program)
        .args(args)
        .output()
        .unwrap_or_else(|e| panic!("could not run {program}: {e}"));
    assert!(
        output.status.success(),
        "{program} {args:?} failed:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

fn main() {
    println!("cargo:rustc-check-cfg=cfg(speech_native)");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=swift");
    let native = env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "macos")
        && env::var("CARGO_CFG_TARGET_ARCH").is_ok_and(|arch| arch == "aarch64");
    if !native {
        return;
    }
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let sherpa = manifest.join("../../vendor/sherpa-onnx");
    let libs = sherpa.join("lib");
    assert!(
        libs.join("libsherpa-onnx-c-api.a").is_file(),
        "The speech libraries are missing. Run `just deps` first."
    );
    println!(
        "cargo:rerun-if-changed={}",
        sherpa.join(".pinned").display()
    );

    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    let swift = manifest.join("swift");
    let sources: Vec<String> = ["Engine.swift", "Markdown.swift"]
        .iter()
        .map(|name| swift.join(name).display().to_string())
        .collect();
    let include = format!("-I{}", sherpa.join("include").display());
    let library = out.join("libstspeech.a");
    let mut args = vec![
        "swiftc",
        "-O",
        "-parse-as-library",
        "-emit-library",
        "-static",
        "-module-name",
        "STSpeech",
        "-target",
        "arm64-apple-macos12.0",
        "-import-objc-header",
    ];
    let header = swift.join("bridge.h").display().to_string();
    args.extend([header.as_str(), "-Xcc", include.as_str(), "-o"]);
    let library_arg = library.display().to_string();
    args.push(&library_arg);
    args.extend(sources.iter().map(String::as_str));
    run("xcrun", &args);

    // Swift's own libraries: the SDK stubs for the system runtime, and the toolchain's static
    // compatibility libraries.
    let sdk = run("xcrun", &["--show-sdk-path"]);
    println!("cargo:rustc-link-search=native={sdk}/usr/lib/swift");
    let compiler = PathBuf::from(run("xcrun", &["--find", "swiftc"]));
    if let Some(toolchain) = compiler.parent().and_then(|bin| bin.parent()) {
        println!(
            "cargo:rustc-link-search=native={}",
            toolchain.join("lib/swift/macosx").display()
        );
    }
    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-lib=static=stspeech");
    println!("cargo:rustc-link-search=native={}", libs.display());
    let mut names: Vec<String> = std::fs::read_dir(&libs)
        .unwrap()
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter(|name| name.starts_with("lib") && name.ends_with(".a"))
        .map(|name| name[3..name.len() - 2].to_owned())
        .collect();
    names.sort();
    for name in names {
        println!("cargo:rustc-link-lib=static={name}");
    }
    for framework in ["Foundation", "AVFoundation", "CoreML"] {
        println!("cargo:rustc-link-lib=framework={framework}");
    }
    println!("cargo:rustc-link-lib=c++");
    println!("cargo:rustc-link-lib=iconv");
    println!("cargo:rustc-cfg=speech_native");
}
