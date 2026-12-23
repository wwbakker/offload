//! `offload`: run a command in a container, with the files of the project you are in. See `DESIGN.md`.

mod cli;
mod config;
mod dockerfile;
mod failure;
mod files;
mod interrupt;
mod project;
mod run;
mod runtime;
mod turn;

use std::process::ExitCode;

use clap::Parser;

/// The exit code when `offload` itself fails, as `docker run` has it.
const OWN_FAILURE: u8 = 125;

fn main() -> ExitCode {
    let cli::Cli { command: cli::Command::Run(asked) } = cli::Cli::parse();
    match run::run(&asked) {
        Ok(code) => ExitCode::from(code),
        Err(failure) => {
            eprintln!("offload: {failure}");
            ExitCode::from(OWN_FAILURE)
        }
    }
}
