mod context;
mod crontab;
mod db;
mod runner;
mod spool;
mod status;
mod util;
mod wizard;

use anyhow::Result;
use clap::{Args, Parser, Subcommand};

#[derive(Parser, Debug)]
#[command(version, about = "Interactive macOS user crontab manager")]
struct Cli {
    #[arg(
        long,
        global = true,
        help = "Target macOS user. Defaults to SUDO_USER when run with sudo."
    )]
    user: Option<String>,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand, Debug)]
enum Command {
    Status,
    Add,
    #[command(name = "rm", alias = "del", alias = "remove", alias = "delete")]
    Remove,
    #[command(name = "__run", hide = true)]
    Run(RunArgs),
}

#[derive(Args, Debug)]
struct RunArgs {
    #[arg(long)]
    id: String,
    #[arg(long = "cmd-b64")]
    cmd_b64: String,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command.unwrap_or(Command::Status) {
        Command::Status => {
            let target = context::resolve_target_user(cli.user)?;
            status::run_status(&target)
        }
        Command::Add => {
            let target = context::resolve_target_user(cli.user)?;
            wizard::add_job(&target)
        }
        Command::Remove => {
            let target = context::resolve_target_user(cli.user)?;
            wizard::remove_job(&target)
        }
        Command::Run(args) => runner::run_logged_command(&args.id, &args.cmd_b64),
    }
}
