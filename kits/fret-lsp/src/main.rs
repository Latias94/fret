#![forbid(unsafe_code)]

use std::{path::PathBuf, process::ExitCode};

const USAGE: &str = "Usage: fret-lsp [--catalog <path>]";

#[tokio::main]
async fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    let catalog = match args.next() {
        None => None,
        Some(flag) if flag == "--catalog" => match args.next() {
            Some(path) if args.next().is_none() => Some(PathBuf::from(path)),
            _ => {
                eprintln!("{USAGE}");
                return ExitCode::FAILURE;
            }
        },
        Some(flag) if flag == "--help" || flag == "-h" => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::FAILURE;
        }
    };
    let catalog = match catalog.map(std::path::absolute).transpose() {
        Ok(catalog) => catalog,
        Err(error) => {
            eprintln!("fret-lsp: {error}");
            return ExitCode::FAILURE;
        }
    };
    fret_lsp::serve_with_catalog(tokio::io::stdin(), tokio::io::stdout(), catalog).await
}
