// Compile the real half-block renderer in this throwaway binary, with access
// to its private fields so that we can replace only the encoder and margin.
fn main() {
    let path = "../src/invite_qr.rs";
    println!("cargo:rerun-if-changed={path}");
    let source = std::fs::read_to_string(path).unwrap();
    let renderer = source.split("/// What the tests").next().unwrap();
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    std::fs::write(out.join("renderer.rs"), renderer.replace("//!", "//")).unwrap();
}
