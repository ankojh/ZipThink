//! Checks the committed build configuration that CI relies on.

use std::{fs, path::Path};

use serde_json::Value;

fn read(path: &str) -> String {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    fs::read_to_string(root.join(path)).unwrap_or_else(|e| panic!("{path}: {e}"))
}

#[test]
fn test_a01_3() {
    let toolchain = read("rust-toolchain.toml");
    assert!(toolchain.contains(r#"channel = "1.100.1""#));
    assert!(toolchain.contains(r#"components = ["rustfmt", "clippy"]"#));
    assert!(read("Cargo.toml").contains(r#"rust-version = "1.100.1""#));
    assert!(read("Cargo.lock").contains(r#"name = "zipthink-core""#));

    let manifest: Value = serde_json::from_str(&read("apps/web/package.json")).unwrap();
    let lock: Value = serde_json::from_str(&read("apps/web/package-lock.json")).unwrap();
    assert_eq!(manifest["engines"]["node"], read("apps/web/.nvmrc").trim());
    let npm = manifest["engines"]["npm"].as_str().unwrap();
    assert_eq!(manifest["packageManager"], format!("npm@{npm}"));
    for section in ["dependencies", "devDependencies"] {
        assert_eq!(manifest[section], lock["packages"][""][section]);
        for (name, version) in manifest[section].as_object().unwrap() {
            let version = version.as_str().unwrap();
            assert!(
                version.split('.').count() == 3
                    && version.chars().all(|c| c.is_ascii_digit() || c == '.'),
                "{name} is not pinned exactly: {version}"
            );
        }
    }

    let workflow = read(".github/workflows/check.yml");
    for required in [
        "permissions:\n  contents: read\n",
        "\n  rust:\n",
        "\n  web:\n",
        "rustup toolchain install",
        "cargo fmt --all --check",
        "cargo clippy --locked --workspace --all-targets -- -D warnings",
        "cargo test --locked --workspace",
        "hashFiles('rust-toolchain.toml', 'Cargo.lock')",
        "node-version-file: apps/web/.nvmrc",
        "hashFiles('apps/web/.nvmrc', 'apps/web/package-lock.json')",
        "npm ci",
        "npm run typecheck",
        "npm test",
        "npm run build",
    ] {
        assert!(workflow.contains(required), "check.yml lacks {required:?}");
    }
    assert!(!workflow.contains(": write"));
    for line in workflow.lines().filter(|line| line.contains("uses:")) {
        let pin = line.split('@').nth(1).and_then(|r| r.split(' ').next());
        assert!(
            pin.is_some_and(|p| p.len() == 40 && p.chars().all(|c| c.is_ascii_hexdigit())),
            "action is not pinned to a commit: {line}"
        );
    }

    let ignored = read(".gitignore");
    let ignored: Vec<_> = ignored.lines().collect();
    for required in [".env", ".env.*", "target/", "node_modules/", "dist/"] {
        assert!(ignored.contains(&required), ".gitignore lacks {required}");
    }
    assert!(!ignored.iter().any(|line| line.contains("lock")));
}
