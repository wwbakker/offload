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
}

#[derive(Args)]
pub struct RunArgs {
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
