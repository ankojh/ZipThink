use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    match args.as_slice() {
        [flag] if flag == "--version" || flag == "-V" => {
            println!("zipthink {}", zipthink_core::VERSION);
            ExitCode::SUCCESS
        }
        // Arguments are not echoed: a mistyped command can contain a secret.
        _ => {
            eprintln!("usage: zipthink --version");
            ExitCode::from(2)
        }
    }
}
