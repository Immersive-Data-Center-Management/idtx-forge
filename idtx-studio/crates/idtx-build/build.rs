fn main() {
    // Cargo may reuse a build-script executable from a shared target directory.
    // Resolve this invocation's checkout rather than baking its compiler's path.
    let manifest = std::path::PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("Cargo manifest directory"));
    let root = manifest.parent().unwrap().parent().unwrap();
    idtx_build_metadata::emit_dependency_versions(root).expect("resolve cook dependency pins");
}
