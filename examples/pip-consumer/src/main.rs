use std::{fs::File, io::BufReader, process::ExitCode};
fn main() -> ExitCode {
    eprintln!("{}", pip_consumer::STATUS);
    let result = std::env::args_os()
        .nth(1)
        .ok_or("usage: pip-consumer FILE")
        .and_then(|path| File::open(path).map_err(|_| "open_failed"))
        .and_then(|file| pip_consumer::replay(BufReader::new(file)));
    match result {
        Ok(runs) if serde_json::to_writer_pretty(std::io::stdout().lock(), &runs).is_ok() => {
            ExitCode::SUCCESS
        }
        Ok(_) => ExitCode::FAILURE,
        Err(code) => {
            eprintln!("{code}");
            ExitCode::FAILURE
        }
    }
}
