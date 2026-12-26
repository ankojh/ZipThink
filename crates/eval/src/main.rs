//! `suite-lint [--freeze] SUITE_DIR`. Exit codes: 0 frozen and valid, 1 rejected,
//! 2 usage.

use std::{env, path::Path, process::ExitCode};

use zipthink_eval::{Suite, freeze};

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let (write, dir) = match args.as_slice() {
        [dir] if !dir.starts_with('-') => (false, dir),
        [flag, dir] if flag == "--freeze" => (true, dir),
        _ => {
            eprintln!("usage: suite-lint [--freeze] SUITE_DIR");
            return ExitCode::from(2);
        }
    };
    let dir = Path::new(dir);
    let result = if write { freeze(dir) } else { Suite::load(dir) };
    match result {
        Ok(suite) => {
            println!(
                "ok {} revision {} cases {} {}",
                suite.suite_id(),
                suite.revision(),
                suite.cases().len(),
                suite.digest()
            );
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
