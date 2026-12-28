//! The web UI is embedded into the binary. It has to be built first (`npm run build` in `web-ui`),
//! but the backend can also be built without it.

fn main() {
    println!("cargo:rerun-if-changed=web-ui/dist");
    if let Err(e) = std::fs::create_dir_all("web-ui/dist") {
        println!("cargo:warning=Could not create web-ui/dist: {e}");
    }
}
