// Rebuild when the UI bundle changes: release builds embed it, and vite writes new hashed file names.
fn main() {
    println!("cargo:rerun-if-changed=../../ui/dist");
}
