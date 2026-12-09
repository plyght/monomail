//! `mm config`: where config.lua is, a starter file, checks and edits.
//! These run without loading the config first, so they can fix a broken one.

use crate::cli::{ConfigCommand, Global};
use crate::editor;
use crate::error::{CliError, Result};
use crate::output::{Mode, Style, json_line};
use crate::term;
use monomail_core::config::Config;
use std::path::PathBuf;

fn path() -> Result<PathBuf> {
    Config::path().ok_or_else(|| {
        CliError::usage("There's no home folder for the config.")
            .hint("Set MONOMAIL_CONFIG to a file, or HOME.")
    })
}

pub fn run(global: &Global, command: &ConfigCommand) -> Result<()> {
    let mode = if global.json {
        Mode::Json
    } else if global.plain || !term::stdout_is_tty() {
        Mode::Plain
    } else {
        Mode::Human
    };
    let style = Style {
        color: mode == Mode::Human
            && !global.no_color
            && std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty())
            && std::env::var("TERM").map_or(true, |t| t != "dumb"),
    };
    let path = path()?;
    match command {
        ConfigCommand::Path => {
            match mode {
                Mode::Json => json_line(&serde_json::json!({
                    "path": path,
                    "exists": path.exists(),
                })),
                _ => println!("{}", path.display()),
            }
            Ok(())
        }
        ConfigCommand::Init { force } => {
            if path.exists() && !force {
                return Err(
                    CliError::usage(format!("{} is already there.", path.display()))
                        .hint("`mm config edit` changes it; --force replaces it with the starter."),
                );
            }
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            monomail_core::write_atomically(&path, Config::default_lua().as_bytes())?;
            match mode {
                Mode::Json => json_line(&serde_json::json!({ "written": path })),
                Mode::Plain => println!("{}", path.display()),
                Mode::Human => println!(
                    "{} Wrote {}. {}",
                    style.green("✓"),
                    path.display(),
                    style.dim("Change it with `mm config edit`.")
                ),
            }
            Ok(())
        }
        ConfigCommand::Check => {
            let exists = path.exists();
            Config::load_from(&path)?;
            match mode {
                Mode::Json => json_line(&serde_json::json!({
                    "path": path,
                    "exists": exists,
                    "ok": true,
                })),
                Mode::Plain => println!("ok\t{}", path.display()),
                Mode::Human if exists => {
                    println!("{} {} is fine.", style.green("✓"), path.display());
                }
                Mode::Human => println!(
                    "{} There's no {}, so the defaults apply. {}",
                    style.green("✓"),
                    path.display(),
                    style.dim("`mm config init` writes a starter.")
                ),
            }
            Ok(())
        }
        ConfigCommand::Edit => {
            if global.no_input || !term::stdin_is_tty() {
                return Err(CliError::usage("Editing the config needs a terminal.")
                    .hint(format!("Edit {} with any editor.", path.display())));
            }
            if !path.exists() {
                if let Some(dir) = path.parent() {
                    std::fs::create_dir_all(dir)?;
                }
                monomail_core::write_atomically(&path, Config::default_lua().as_bytes())?;
            }
            // The editor setting may be what's broken.
            let config = Config::load_from(&path).unwrap_or_default();
            let editor = editor::command(&config);
            loop {
                let status = std::process::Command::new("sh")
                    .arg("-c")
                    .arg(format!("{editor} \"$1\""))
                    .arg("sh")
                    .arg(&path)
                    .status()
                    .map_err(|e| CliError::failed(format!("Couldn't start {editor}: {e}.")))?;
                if !status.success() {
                    return Err(CliError::failed(format!("{editor} quit with {status}.")));
                }
                match Config::load_from(&path) {
                    Ok(_) => {
                        if mode == Mode::Human {
                            println!("{} {} is fine.", style.green("✓"), path.display());
                        }
                        return Ok(());
                    }
                    Err(e) => {
                        eprintln!("{} {e}", style.red("error:"));
                        if !term::confirm("Edit it again?") {
                            return Err(e.into());
                        }
                    }
                }
            }
        }
        ConfigCommand::Show => {
            let config = Config::load_from(&path)?;
            match mode {
                Mode::Json => json_line(&config),
                _ => println!(
                    "{}",
                    serde_json::to_string_pretty(&config)
                        .map_err(|e| CliError::failed(e.to_string()))?
                ),
            }
            Ok(())
        }
    }
}
