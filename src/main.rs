use std::io::{self, BufWriter, IsTerminal};
use std::process::ExitCode;

use clap::Parser;
use lsplus::app::{self, EngineChoice};
use lsplus::cli::Cli;

fn is_broken_pipe(e: &anyhow::Error) -> bool {
    e.chain()
        .any(|c| c.downcast_ref::<io::Error>().is_some_and(|io| io.kind() == io::ErrorKind::BrokenPipe))
}

fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(e) => {
            let _ = e.print();
            return ExitCode::from(if e.use_stderr() { 2 } else { 0 });
        }
    };
    let stdout = io::stdout();
    let is_terminal = stdout.is_terminal();
    let out = BufWriter::with_capacity(256 * 1024, stdout.lock());
    match app::run(&cli, EngineChoice::Auto, out, is_terminal) {
        Ok(0) => ExitCode::from(1),
        Ok(_) => ExitCode::SUCCESS,
        // The reader closed the pipe (`lsplus | head`): stop without a message.
        Err(e) if is_broken_pipe(&e) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("lsplus: {e:#}");
            ExitCode::from(2)
        }
    }
}
