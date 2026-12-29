//! `zipthink serve` offers a one-click link on the terminal, and only there.

use std::{
    fs,
    io::Write,
    os::unix::fs::PermissionsExt,
    process::{Command, Stdio},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

fn wait_for<T>(mut find: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(found) = find() {
            return found;
        }
        // The output holds sign-in codes, so it is not repeated here.
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "zipthink serve did not answer in time"
        );
        thread::sleep(Duration::from_millis(50));
    }
}

/// Every `(code, link)` pair that the terminal showed, in order.
fn offers(terminal: &str) -> Vec<(String, String)> {
    let mut pairs = Vec::new();
    let mut lines = terminal.lines().map(str::trim_end);
    while let Some(line) = lines.next() {
        let Some(code) =
            line.strip_prefix("sign-in code (one use, 5 minutes; press Enter for a new one): ")
        else {
            continue;
        };
        // The link follows at once; a terminal ends lines with CR LF.
        if let Some(link) = lines.next().and_then(|next| next.strip_prefix("open: ")) {
            pairs.push((code.to_owned(), link.to_owned()));
        }
    }
    pairs
}

#[test]
fn the_link_goes_to_the_terminal_and_never_to_the_logs() {
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("config.yaml");
    let example = concat!(env!("CARGO_MANIFEST_DIR"), "/../../config/example.yaml");
    fs::write(&config, fs::read(example).unwrap()).unwrap();
    fs::set_permissions(&config, fs::Permissions::from_mode(0o600)).unwrap();
    let (out, err) = (
        directory.path().join("out.log"),
        directory.path().join("err.log"),
    );
    let quote = |text: &str| format!("'{}'", text.replace('\'', "'\\''"));
    let command = format!(
        "{} serve --config {} --listen 127.0.0.1:0 >{} 2>{}",
        quote(env!("CARGO_BIN_EXE_zipthink")),
        quote(config.to_str().unwrap()),
        quote(out.to_str().unwrap()),
        quote(err.to_str().unwrap()),
    );
    // `script` gives the server a controlling terminal; its output goes to files.
    let mut child = Command::new("script")
        .args(["-qfec", &command, "/dev/null"])
        .current_dir(directory.path())
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", directory.path())
        .env("XDG_DATA_HOME", directory.path().join("data"))
        .env("ZIPTHINK_API_KEY", "zt-serve-open-key-0123456789abcdef")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let terminal = Arc::new(Mutex::new(Vec::new()));
    let sink = terminal.clone();
    let mut pipe = child.stdout.take().unwrap();
    thread::spawn(move || {
        let mut buffer = [0; 4096];
        while let Ok(read @ 1..) = std::io::Read::read(&mut pipe, &mut buffer) {
            sink.lock().unwrap().extend_from_slice(&buffer[..read]);
        }
    });
    let shown = || String::from_utf8_lossy(&terminal.lock().unwrap()).into_owned();

    // Wait on the terminal output first; stdout is block-buffered when redirected
    // to a file, so it is read after the process exits and flushes.
    let (code, link) = wait_for(|| offers(&shown()).into_iter().next());
    assert!(!code.is_empty() && code.bytes().all(|b| b.is_ascii_hexdigit()));
    let (origin, rest) = link.split_once("/#code=").expect("link has /#code=");
    assert!(origin.starts_with("http://127.0.0.1:"), "{origin}");
    assert_eq!(rest, code);

    // Enter makes both lines again, with a new code.
    child.stdin.as_mut().unwrap().write_all(b"\n").unwrap();
    let (again, link) = wait_for(|| offers(&shown()).into_iter().nth(1));
    assert_ne!(again, code);
    assert_eq!(link, format!("{origin}/#code={again}"));

    child.stdin.as_mut().unwrap().write_all(b"\x03").unwrap();
    let start = Instant::now();
    while child.try_wait().unwrap().is_none() {
        if start.elapsed() > Duration::from_secs(5) {
            child.kill().unwrap();
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    child.wait().unwrap();

    let stdout = fs::read_to_string(&out).unwrap_or_default();
    let stderr = fs::read_to_string(&err).unwrap_or_default();
    assert!(stdout.contains(&format!("zipthink serving {origin} (mode observe)\n")));
    assert!(stdout.contains(&format!("web app: {origin}/\n")));
    assert!(!stdout.contains("/setup"));

    // Standard output and error never carry a code or the link.
    let files = format!("{stdout}{stderr}");
    for secret in ["sign-in code", "open:", "#code=", &code, &again] {
        assert!(!files.contains(secret), "the terminal line reached a log");
    }
}
