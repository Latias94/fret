#![forbid(unsafe_code)]

use std::process::ExitCode;

#[tokio::main]
async fn main() -> ExitCode {
    fret_lsp::serve(tokio::io::stdin(), tokio::io::stdout()).await
}
