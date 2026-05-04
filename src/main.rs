mod context;
mod crontab;
mod db;
mod runner;
mod spool;
mod status;
mod util;

use anyhow::Result;
use clap::Parser;
use std::ffi::OsString;

#[derive(Parser, Debug)]
#[command(version, about = "Interactive macOS user crontab manager")]
struct Cli {
    #[arg(
        long,
        help = "Target macOS user. Defaults to SUDO_USER when run with sudo."
    )]
    user: Option<String>,
}

#[derive(Parser, Debug)]
#[command(name = "__run", hide = true)]
struct RunArgs {
    #[arg(long)]
    id: String,
    #[arg(long = "cmd-b64")]
    cmd_b64: String,
}

fn main() -> Result<()> {
    if let Some(args) = parse_internal_run_args() {
        return runner::run_logged_command(&args.id, &args.cmd_b64);
    }

    let cli = Cli::parse();
    let target = context::resolve_target_user(cli.user)?;
    status::run_status(&target)
}

fn parse_internal_run_args() -> Option<RunArgs> {
    let mut args = std::env::args_os();
    let program = args.next()?;
    let first = args.next()?;
    if first != "__run" {
        return None;
    }

    let run_args = std::iter::once(program)
        .chain(args)
        .collect::<Vec<OsString>>();
    Some(RunArgs::parse_from(run_args))
}
