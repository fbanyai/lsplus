use std::io::{self, BufWriter, IsTerminal};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::Context;
use clap::Parser;
use lsplus::app::{self, EngineChoice};
use lsplus::cli::Cli;
use lsplus::ntfs::sys;

fn is_broken_pipe(e: &anyhow::Error) -> bool {
    e.chain()
        .any(|c| c.downcast_ref::<io::Error>().is_some_and(|io| io.kind() == io::ErrorKind::BrokenPipe))
}

/// What starts the GUI: `lsplus-gui.exe` beside `exe`, with PATH and PATTERN as its arguments.
fn gui_start(exe: &Path, cli: &Cli) -> (PathBuf, Vec<OsString>) {
    let args = cli.path.iter().cloned().chain(cli.pattern.iter().map(OsString::from)).collect();
    (exe.with_file_name("lsplus-gui.exe"), args)
}

/// Starts the GUI and does not wait for it. The shell starts it: a child of `Command` gets the
/// handles of lsplus, and then `lsplus --gui | more` blocks until the GUI closes.
fn open_gui(cli: &Cli) -> anyhow::Result<()> {
    let exe = std::env::current_exe().context("cannot find the folder of lsplus.exe")?;
    let (gui, args) = gui_start(&exe, cli);
    sys::start_program(&gui, &args).with_context(|| format!("cannot start {}", gui.display()))
}

fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(e) => {
            let _ = e.print();
            return ExitCode::from(if e.use_stderr() { 2 } else { 0 });
        }
    };
    if cli.gui {
        return match open_gui(&cli) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("lsplus: {e:#}");
                ExitCode::from(2)
            }
        };
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gui_start_uses_the_sibling_exe_and_only_path_and_pattern() {
        let cli = Cli::try_parse_from(["lsplus", "--gui", "-r", "--ext", "rs", r"C:\Temp", "*.log"]).unwrap();
        let (gui, args) = gui_start(Path::new(r"D:\Tools\lsplus\lsplus.exe"), &cli);
        assert_eq!(gui, Path::new(r"D:\Tools\lsplus\lsplus-gui.exe"));
        assert_eq!(args, [r"C:\Temp", "*.log"]);

        let cli = Cli::try_parse_from(["lsplus", "--gui"]).unwrap();
        assert!(gui_start(Path::new(r"D:\x\lsplus.exe"), &cli).1.is_empty());
    }
}
