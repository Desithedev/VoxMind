//! Build script ensuring `../dist` exists before `tauri_build::build()` runs.

fn main() {
    let dist_dir = std::path::Path::new("../dist");
    if !dist_dir.exists() {
        if let Err(err) = std::fs::create_dir_all(dist_dir) {
            println!("cargo:warning=failed to create ../dist directory: {err}");
        }
    }
    tauri_build::build();
}
