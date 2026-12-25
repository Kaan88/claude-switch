use sha2::{Digest, Sha256};

fn main() {
    // Both git checkouts and Cargo's git cache must produce the same ID.
    let mut hash = Sha256::new();
    for path in ["Cargo.toml", "build.rs", "src/lib.rs", "src/turn.rs"] {
        println!("cargo:rerun-if-changed={path}");
        hash.update(path);
        hash.update([0]);
        hash.update(std::fs::read_to_string(path).unwrap().replace("\r\n", "\n"));
        hash.update([0]);
    }
    use std::fmt::Write;
    let mut id = String::with_capacity(64);
    for byte in hash.finalize() {
        write!(id, "{byte:02x}").unwrap();
    }
    println!("cargo:rustc-env=CLAUDE_CLI_ID={id}");
}
