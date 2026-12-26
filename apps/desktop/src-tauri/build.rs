use std::fs;
use std::path::Path;

fn main() {
    // `tauri.conf.json` bundles these dirs. They are gitignored Vite output, so
    // create empty placeholders when `cargo clippy` / `cargo test` run without a
    // prior `make desktop` Portal build.
    ensure_portal_dist("../../admin/dist");
    ensure_portal_dist("../../user/dist");
    tauri_build::build()
}

fn ensure_portal_dist(path: &str) {
    let path = Path::new(path);
    if !path.exists() {
        fs::create_dir_all(path).unwrap_or_else(|err| {
            panic!("create portal resource dir {}: {err}", path.display());
        });
    }
    println!("cargo:rerun-if-changed={}", path.display());
}
