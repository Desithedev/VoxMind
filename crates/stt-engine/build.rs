//! Ensures `sherpa-onnx` and `onnxruntime` Windows runtime DLLs are also placed next to
//! test binaries in `target/<profile>/deps` so Windows does not shadow them with `System32\onnxruntime.dll`.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

const WINDOWS_RUNTIME_DLLS: &[&str] = &[
    "onnxruntime.dll",
    "onnxruntime_providers_shared.dll",
    "sherpa-onnx-c-api.dll",
    "sherpa-onnx-cxx-api.dll",
];

fn main() {
    println!("cargo:rerun-if-changed=build.rs");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    if env::var_os("DOCS_RS").is_some() {
        return;
    }

    let Ok(out_dir) = env::var("OUT_DIR") else {
        return;
    };
    let Some(profile_dir) = profile_dir_from_out_dir(Path::new(&out_dir)) else {
        return;
    };
    let deps_dir = profile_dir.join("deps");
    if fs::create_dir_all(&deps_dir).is_err() {
        return;
    }

    for dll in WINDOWS_RUNTIME_DLLS {
        let src = profile_dir.join(dll);
        if !src.is_file() {
            continue;
        }
        let dst = deps_dir.join(dll);
        if needs_copy(&src, &dst) {
            let _ = fs::copy(&src, &dst);
        }
    }
}

fn profile_dir_from_out_dir(out_dir: &Path) -> Option<PathBuf> {
    // OUT_DIR is <target>/<profile>/build/<crate>-<hash>/out
    out_dir.ancestors().nth(3).map(Path::to_path_buf)
}

fn needs_copy(src: &Path, dst: &Path) -> bool {
    let Ok(src_meta) = fs::metadata(src) else {
        return false;
    };
    let Ok(dst_meta) = fs::metadata(dst) else {
        return true;
    };
    src_meta.len() != dst_meta.len() || src_meta.modified().ok() != dst_meta.modified().ok()
}
