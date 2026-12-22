mod db;
mod doctor;
mod input;
mod remote;
mod status;

use std::io::{self, IsTerminal, Write};
use std::path::Path;

use chrono::Local;
use clap::{Parser, Subcommand};
use tokencup_store::default_db_path;

const MISSING_DB: &str = "tokencup: open the app once to index usage";
const UNAVAILABLE_DB: &str = "tokencup: usage data unavailable (see tokencup doctor)";

#[derive(Parser)]
#[command(
    name = "tokencup",
    bin_name = "tokencup",
    version,
    about = "Local usage and quotas for coding harnesses"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Show usage and quotas for a terminal status line.
    Status {
        /// Output as line, json, or a template such as '{today_cost} {quota_5h}'.
        #[arg(long, default_value = "line")]
        format: String,
        /// Show today's usage for the project at this directory.
        #[arg(long)]
        cwd: Option<String>,
        /// Disable ANSI quota colors.
        #[arg(long)]
        no_color: bool,
    },
    /// Show the database, local source detection, and quota freshness.
    Doctor,
    /// Read remote usage from JSON or JSONL on stdin.
    Remote(remote::Args),
}

fn main() {
    let command = Cli::parse().command;
    let path = default_db_path();
    let now = Local::now().fixed_offset();
    let output = match command {
        Command::Remote(args) => {
            if let Err(message) = remote::run(args, path.as_deref()) {
                eprintln!("tokencup remote: {message}");
                std::process::exit(1);
            }
            return;
        }
        Command::Status {
            format,
            cwd,
            no_color,
        } => run_status(path.as_deref(), now, &format, cwd.as_deref(), no_color),
        Command::Doctor => doctor::report(path.as_deref(), now.timestamp_millis()),
    };
    // A prompt can close its output pipe before this process exits.
    let _ = writeln!(io::stdout().lock(), "{output}");
}

fn run_status(
    path: Option<&Path>,
    now: chrono::DateTime<chrono::FixedOffset>,
    format: &str,
    cwd: Option<&str>,
    no_color: bool,
) -> String {
    let Some(path) = path else {
        return MISSING_DB.into();
    };
    let conn = match db::open(path) {
        Ok(conn) => conn,
        Err(_) if matches!(path.try_exists(), Ok(false)) => return MISSING_DB.into(),
        Err(_) => return UNAVAILABLE_DB.into(),
    };
    if let Err(error @ tokencup_store::StoreError::NewerSchema(_)) =
        tokencup_store::schema_version(&conn)
    {
        return error.to_string();
    }
    let input = input::from_stdin();
    let color = status::use_color(
        no_color,
        std::env::var_os("NO_COLOR").is_some(),
        io::stdout().is_terminal(),
        input.is_some(),
    );
    let cwd = cwd.or_else(|| input.as_ref().and_then(|input| input.cwd.as_deref()));
    db::read_status(&conn, now, cwd)
        .ok()
        .and_then(|data| data.render(format, color, now.timestamp_millis()).ok())
        .unwrap_or_else(|| UNAVAILABLE_DB.into())
}

#[cfg(test)]
mod tests;
