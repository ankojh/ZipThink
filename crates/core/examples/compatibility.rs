//! Regenerates `docs/compatibility.md` from `config/capabilities/`.
//!
//! `cargo run --locked -p zipthink-core --example compatibility`

use std::{fs, path::Path, process::ExitCode};

use zipthink_core::capability::{Document, Registry};

/// Every `.json` file under `root/dir`, as `(path from root, text)`.
pub fn read(root: &Path, dir: &str) -> Result<Vec<(String, String)>, String> {
    let fail = |e: std::io::Error| format!("{dir}: {e}");
    let mut files = Vec::new();
    for entry in fs::read_dir(root.join(dir)).map_err(fail)? {
        let entry = entry.map_err(fail)?;
        let path = format!("{dir}/{}", entry.file_name().to_string_lossy());
        if entry.file_type().map_err(fail)?.is_dir() {
            files.extend(read(root, &path)?);
        } else if path.ends_with(".json") {
            let text = fs::read_to_string(entry.path()).map_err(fail)?;
            files.push((path, text));
        }
    }
    Ok(files)
}

/// Loads the registry below `root`, rendering only if every row is valid.
pub fn render(root: &Path) -> Result<String, String> {
    let files = read(root, "config/capabilities")?;
    let documents: Vec<_> = files
        .iter()
        .map(|(path, text)| Document { path, text })
        .collect();
    let registry = Registry::load(&documents).map_err(|e| e.to_string())?;
    Ok(registry.render_matrix())
}

/// Replaces the published document, or leaves it untouched on any error.
pub fn publish(root: &Path) -> Result<(), String> {
    let matrix = render(root)?;
    let out = root.join("docs/compatibility.md");
    let staged = out.with_extension("md.tmp");
    fs::write(&staged, matrix)
        .and_then(|()| fs::rename(&staged, &out))
        .map_err(|e| format!("docs/compatibility.md: {e}"))
}

fn main() -> ExitCode {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    match publish(&root) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}
