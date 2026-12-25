//! What can be typed.

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};

#[derive(Parser)]
#[command(version, about)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand)]
pub enum Command {
    /// Run a command in a container, with this project's files. Its exit code is the command's own.
    Run(RunArgs),
    /// The jobs: what waits, what runs, and what ended in the last day
    List {
        /// Only those on this machine: its name in Tailscale, or here
        #[arg(long, value_name = "MACHINE")]
        on: Option<String>,
    },
    /// What a job said, from its start, and what it goes on to say. Ends as `run` would have, results included.
    Logs {
        job: String,
        /// The machine it is on, when it is not one of yours
        #[arg(long, value_name = "MACHINE")]
        on: Option<String>,
    },
    /// Stop a job. A second time does not wait for it to end by itself.
    Stop {
        job: String,
        /// The machine it is on, when it is not one of yours
        #[arg(long, value_name = "MACHINE")]
        on: Option<String>,
    },
    /// The machines that can be given work, and how busy they are
    Machines,
    /// Be the service that runs the jobs. It is started by itself when a job needs it.
    Serve {
        /// Have it run from login on, instead of being it now
        #[arg(long, conflicts_with = "uninstall")]
        install: bool,
        /// Undo that
        #[arg(long)]
        uninstall: bool,
    },
}

#[derive(Args)]
pub struct RunArgs {
    /// The machine to run on, instead of the best one: its name in Tailscale, or here
    #[arg(long, value_name = "MACHINE")]
    pub on: Option<String>,

    /// The image to run in, instead of what the project says
    #[arg(long, conflicts_with = "dockerfile")]
    pub image: Option<String>,

    /// The Dockerfile to run in, instead of what the project says
    #[arg(long, value_name = "FILE")]
    pub dockerfile: Option<PathBuf>,

    /// A result to keep, relative to the project: it is copied to .offload/<job>/
    #[arg(long, value_name = "PATH")]
    pub out: Vec<PathBuf>,

    /// A variable to pass on: NAME for the value it has here, or NAME=VALUE
    #[arg(long, value_name = "NAME[=VALUE]")]
    pub env: Vec<String>,

    /// Show how the environment is built
    #[arg(long, short)]
    pub verbose: bool,

    /// The command, after --
    #[arg(last = true, required = true)]
    pub command: Vec<String>,
}
