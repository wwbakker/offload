//! `offload`: run a command in a container, with the files of the project you are in. See `DESIGN.md`.
//!
//! A caller (`run`, `follow`, `list`) and the service (`service`, `job`) are one program that talks to
//! itself (`wire`): the caller says what the job is, and the service runs it.

mod choose;
mod cli;
mod client;
mod config;
mod dockerfile;
mod failure;
mod files;
mod follow;
mod install;
mod job;
mod journal;
mod keep;
mod list;
mod machine;
mod machines;
mod network;
mod places;
mod project;
mod queue;
mod run;
mod runtime;
mod service;
mod stopping;
mod store;
mod tailnet;
mod turn;
mod wire;

use std::process::ExitCode;

use clap::Parser;

use crate::{cli::Command, places::Places};

/// The exit code when `offload` itself fails, as `docker run` has it.
pub const OWN_FAILURE: u8 = 125;

fn main() -> ExitCode {
    let places = Places::usual();
    let ended = match cli::Cli::parse().command {
        Command::Run(asked) => run::run(&places, &asked),
        Command::List { on } => list::list(&places, on.as_deref()).map(|()| 0),
        Command::Logs { job, on } => follow::logs(&places, on.as_deref(), &job),
        Command::Stop { job, on } => machines::that_has(&places, on.as_deref(), &job)
            .and_then(|machine| client::stop(&places, &machine, &job))
            .map(|()| 0),
        Command::Machines => {
            machines::show(&places);
            Ok(0)
        }
        Command::Serve { install: true, .. } => install::install(&places).map(|()| 0),
        Command::Serve { uninstall: true, .. } => install::uninstall(&places).map(|()| 0),
        Command::Serve { .. } => service::serve(places).map(|()| 0),
    };
    match ended {
        Ok(code) => ExitCode::from(code),
        Err(failure) => {
            eprintln!("offload: {failure}");
            ExitCode::from(OWN_FAILURE)
        }
    }
}
