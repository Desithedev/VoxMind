//! Build script ensuring `../dist` exists and staging Windows `sherpa-onnx` native DLLs
//! for Tauri v2 MSI/NSIS bundling before `tauri_build::build()` runs.

use std::path::{Path, PathBuf};

const WINDOWS_NATIVE_DLLS: [&str; 4] = [
    "onnxruntime.dll",
    "onnxruntime_providers_shared.dll",
    "sherpa-onnx-c-api.dll",
    "sherpa-onnx-cxx-api.dll",
];

fn main() {
    let dist_dir = Path::new("../dist");
    if !dist_dir.exists() {
        if let Err(err) = std::fs::create_dir_all(dist_dir) {
            println!("cargo:warning=failed to create ../dist directory: {err}");
        }
    }

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        stage_windows_native_dlls();
    }

    tauri_build::build();
}

fn stage_windows_native_dlls() {
    println!("cargo:rerun-if-env-changed=SHERPA_ONNX_LIB_DIR");
    println!("cargo:rerun-if-changed=tauri.windows.conf.json");

    let manifest_dir = match std::env::var_os("CARGO_MANIFEST_DIR") {
        Some(dir) => PathBuf::from(dir),
        None => PathBuf::from("."),
    };
    let dest_dir = manifest_dir.join("native-libs");
    if let Err(err) = std::fs::create_dir_all(&dest_dir) {
        println!("cargo:warning=failed to create native-libs directory: {err}");
        return;
    }

    let search_dirs = collect_dll_search_dirs(&manifest_dir);
    for dll in WINDOWS_NATIVE_DLLS {
        let Some(src) = find_dll(&search_dirs, dll) else {
            println!(
                "cargo:warning=native runtime DLL `{dll}` not found in SHERPA_ONNX_LIB_DIR or \
                 target directories; Tauri bundle may fail until sherpa-onnx-sys builds"
            );
            continue;
        };
        println!("cargo:rerun-if-changed={}", src.display());
        let dst = dest_dir.join(dll);
        if should_copy(&src, &dst) {
            if let Err(err) = std::fs::copy(&src, &dst) {
                println!(
                    "cargo:warning=failed to stage {} to {}: {err}",
                    src.display(),
                    dst.display()
                );
            }
        }
    }
}

fn collect_dll_search_dirs(manifest_dir: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();

    if let Some(lib_dir) = std::env::var_os("SHERPA_ONNX_LIB_DIR").map(PathBuf::from) {
        dirs.push(lib_dir);
    }

    if let Some(out_dir) = std::env::var_os("OUT_DIR").map(PathBuf::from) {
        // OUT_DIR is `<target>/<profile>/build/<pkg>-<hash>/out` (or with target triple).
        if let Some(profile_dir) = out_dir.ancestors().nth(3) {
            dirs.push(profile_dir.to_path_buf());
        }
        if let Some(target_root) = out_dir.ancestors().nth(4) {
            push_prebuilt_lib_dirs(target_root, &mut dirs);
        }
        if let Some(target_root) = out_dir.ancestors().nth(5) {
            push_prebuilt_lib_dirs(target_root, &mut dirs);
        }
    }

    if let Some(target_dir) = std::env::var_os("CARGO_TARGET_DIR").map(PathBuf::from) {
        if let Ok(profile) = std::env::var("PROFILE") {
            dirs.push(target_dir.join(&profile));
        }
        push_prebuilt_lib_dirs(&target_dir, &mut dirs);
        dirs.push(target_dir.join("release"));
        dirs.push(target_dir.join("debug"));
    } else {
        let workspace_target = manifest_dir.join("..").join("..").join("..").join("target");
        if let Ok(profile) = std::env::var("PROFILE") {
            dirs.push(workspace_target.join(&profile));
        }
        push_prebuilt_lib_dirs(&workspace_target, &mut dirs);
        dirs.push(workspace_target.join("release"));
        dirs.push(workspace_target.join("debug"));
    }

    dirs
}

fn push_prebuilt_lib_dirs(target_root: &Path, dirs: &mut Vec<PathBuf>) {
    let prebuilt = target_root.join("sherpa-onnx-prebuilt");
    let Ok(entries) = std::fs::read_dir(prebuilt) else {
        return;
    };
    for entry in entries.flatten() {
        let lib_dir = entry.path().join("lib");
        if lib_dir.is_dir() {
            dirs.push(lib_dir);
        }
    }
}

fn find_dll(search_dirs: &[PathBuf], file_name: &str) -> Option<PathBuf> {
    search_dirs
        .iter()
        .map(|dir| dir.join(file_name))
        .find(|candidate| candidate.is_file())
}

fn should_copy(src: &Path, dst: &Path) -> bool {
    let Ok(src_meta) = std::fs::metadata(src) else {
        return false;
    };
    let Ok(dst_meta) = std::fs::metadata(dst) else {
        return true;
    };
    if src_meta.len() != dst_meta.len() {
        return true;
    }
    match (src_meta.modified(), dst_meta.modified()) {
        (Ok(src_time), Ok(dst_time)) => src_time > dst_time,
        _ => true,
    }
}
