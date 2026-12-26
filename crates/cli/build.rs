//! With `ZIPTHINK_EMBED_WEB` set to a web build, that build is compiled into the
//! binary. Without it the binary reads the build from the checkout, as before.

use std::{env, fmt::Write, fs, path::Path, path::PathBuf};

fn main() {
    println!("cargo::rerun-if-env-changed=ZIPTHINK_EMBED_WEB");
    println!("cargo::rustc-check-cfg=cfg(embedded_web)");
    let mut files = Vec::new();
    if let Some(build) = env::var_os("ZIPTHINK_EMBED_WEB").map(PathBuf::from) {
        assert!(build.is_absolute(), "ZIPTHINK_EMBED_WEB must be absolute");
        read(&build, "", &mut files);
        assert!(
            files.iter().any(|(path, _)| path == "/index.html"),
            "ZIPTHINK_EMBED_WEB holds no web build"
        );
        println!("cargo::rerun-if-changed={}", build.display());
        println!("cargo::rustc-cfg=embedded_web");
    }
    files.sort();
    let mut code = String::from("pub const FILES: &[(&str, &[u8])] = &[\n");
    for (path, file) in files {
        println!("cargo::rerun-if-changed={}", file.display());
        writeln!(code, "    ({path:?}, include_bytes!({file:?})),").unwrap();
    }
    code.push_str("];\n");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("web.rs");
    fs::write(out, code).unwrap();
}

/// As the server reads a build: no symbolic links and no hidden files.
fn read(directory: &Path, prefix: &str, files: &mut Vec<(String, PathBuf)>) {
    for entry in fs::read_dir(directory).expect("cannot read the web build") {
        let entry = entry.unwrap();
        let name = entry
            .file_name()
            .into_string()
            .expect("a file name is not text");
        if name.starts_with('.') {
            continue;
        }
        let path = format!("{prefix}/{name}");
        let kind = entry.file_type().unwrap();
        if kind.is_dir() {
            read(&entry.path(), &path, files);
        } else if kind.is_file() {
            files.push((path, entry.path()));
        }
    }
}
