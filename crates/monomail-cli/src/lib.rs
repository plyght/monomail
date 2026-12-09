//! `mm`: Monomail from the command line. Every command calls
//! [`monomail_core::service::Mail`], as the window and the MCP server do,
//! so all three behave alike.

pub mod cli;
mod commands;
pub mod ctx;
pub mod editor;
pub mod error;
pub mod output;
pub mod resolve;
pub mod shapes;
pub mod term;
pub mod time;

use clap::Parser;
use cli::{Cli, Command};
use error::{CliError, Kind};
use output::Style;

/// Runs `mm` with these arguments and returns its exit status.
pub fn main_with(args: impl IntoIterator<Item = std::ffi::OsString>) -> i32 {
    let cli = match Cli::try_parse_from(args) {
        Ok(cli) => cli,
        Err(e) => {
            let _ = e.print();
            return match e.kind() {
                clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion => 0,
                _ => Kind::Usage.exit_code(),
            };
        }
    };
    let json = cli.global.json;
    let quiet = cli.global.quiet;
    match run(cli) {
        Ok(()) => 0,
        Err(e) => {
            report(&e, json, quiet);
            e.kind.exit_code()
        }
    }
}

fn run(cli: Cli) -> error::Result<()> {
    // The MCP server owns stdout; nothing else may print there.
    if let Command::Mcp { profile } = &cli.command {
        let profile = match profile {
            cli::McpProfile::Core => monomail_core::mcp::Profile::Core,
            cli::McpProfile::All => monomail_core::mcp::Profile::All,
        };
        return monomail_core::mcp::serve_stdio(Some(profile))
            .map_err(|e| CliError::failed(format!("The MCP server stopped: {e}")));
    }
    // `mm config` must work with a broken config, to fix it.
    if let Command::Config { command } = &cli.command {
        return commands::config::run(&cli.global, command);
    }
    let mut ctx = ctx::Ctx::new(&cli.global)?;
    commands::run(&mut ctx, cli.command)
}

/// Prints an error on stderr: a line and what to do next, or JSON for
/// `--json`.
fn report(e: &CliError, json: bool, quiet: bool) {
    if json {
        let body = serde_json::json!({
            "error": {
                "code": e.kind.name(),
                "message": e.message,
                "hint": e.hint,
                "exit": e.kind.exit_code(),
            }
        });
        eprintln!("{body}");
        return;
    }
    let style = Style {
        color: term::stderr_is_tty()
            && std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty())
            && std::env::var("TERM").map_or(true, |t| t != "dumb"),
    };
    if e.kind == Kind::Interrupted && e.message == "Interrupted." {
        eprintln!();
        return;
    }
    eprintln!("{} {}", style.red("error:"), e.message);
    if let Some(hint) = &e.hint
        && !quiet
    {
        eprintln!("{} {hint}", style.dim("hint:"));
    }
}
