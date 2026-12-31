//! Embed only the production console. A Rust-only build still provides the API.
use std::{env, fs, io, path::Path};
fn collect(root: &Path, dir: &Path, output: &mut String) -> io::Result<()> {
    let mut entries = fs::read_dir(dir)?.collect::<io::Result<Vec<_>>>()?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        let kind = entry.file_type()?;
        if kind.is_dir() {
            collect(root, &path, output)?;
        }
        if !kind.is_file() {
            continue;
        }
        let name = path
            .strip_prefix(root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        // Cargo may reuse OUT_DIR for a checkout at another location. Resolve
        // the asset in the package being compiled, never in the previous tree.
        output.push_str(&format!(
            "{name:?} => Some(include_bytes!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/web/dist/\", {name:?}))),\n"
        ));
    }
    Ok(())
}
fn main() -> io::Result<()> {
    let root = Path::new("web/dist");
    println!("cargo:rerun-if-changed=web/dist");
    let mut data = String::from("fn asset(name:&str)->Option<&'static [u8]>{match name {\n");
    if root.exists() {
        collect(root, root, &mut data)?;
    }
    if data.contains("include_bytes!") {
        data.push_str("_=>None}}");
    } else {
        data = String::from("fn asset(_: &str)->Option<&'static [u8]>{None}");
    }
    fs::write(
        Path::new(&env::var_os("OUT_DIR").unwrap()).join("assets.rs"),
        data,
    )
}
