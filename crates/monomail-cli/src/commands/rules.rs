//! `mm rules`: the rules that sort new mail, as JSON.

use crate::cli::RulesCommand;
use crate::ctx::Ctx;
use crate::editor;
use crate::error::{CliError, Result};
use crate::output::{self, Mode, clean, field, json_line};
use crate::term;
use monomail_core::rules::{Condition, Field, Rule, Test, Then};
use std::io::Read;

pub fn run(ctx: &mut Ctx, command: Option<RulesCommand>) -> Result<()> {
    match command.unwrap_or(RulesCommand::List) {
        RulesCommand::List => list(ctx),
        RulesCommand::Export => {
            let rules = ctx.mail()?.rules();
            println!("{}", pretty(&rules)?);
            Ok(())
        }
        RulesCommand::Import { file, config } => {
            let rules = if config {
                ctx.config.rules.clone().ok_or_else(|| {
                    CliError::usage("config.lua has no `rules`.")
                        .hint("Add `rules = { ... }` to it; see docs/config.md.")
                })?
            } else {
                let file = file.unwrap_or_else(|| "-".into());
                let text = if file == "-" {
                    let mut text = String::new();
                    std::io::stdin().read_to_string(&mut text)?;
                    text
                } else {
                    std::fs::read_to_string(&file)
                        .map_err(|e| CliError::not_found(format!("Can't read {file}: {e}.")))?
                };
                parse(&text)?
            };
            save(ctx, &rules)
        }
        RulesCommand::Edit => {
            if !ctx.interactive {
                return Err(CliError::usage("Editing rules needs a terminal.")
                    .hint("Use `mm rules export` and `mm rules import FILE` instead."));
            }
            let mut text = pretty(&ctx.mail()?.rules())?;
            loop {
                text = editor::edit(&ctx.config, &text, ".json")?;
                match parse(&text) {
                    Ok(rules) => return save(ctx, &rules),
                    Err(e) => {
                        eprintln!("{}", e.message);
                        if !term::confirm("Edit them again?") {
                            return Err(CliError::usage("The rules weren't changed."));
                        }
                    }
                }
            }
        }
    }
}

fn pretty(rules: &[Rule]) -> Result<String> {
    serde_json::to_string_pretty(rules).map_err(|e| CliError::failed(e.to_string()))
}

fn parse(text: &str) -> Result<Vec<Rule>> {
    serde_json::from_str(text).map_err(|e| {
        CliError::usage(format!("The rules don't read as JSON rules: {e}."))
            .hint("See the shape with `mm rules export`.")
    })
}

fn save(ctx: &mut Ctx, rules: &[Rule]) -> Result<()> {
    for rule in rules {
        if rule.name.trim().is_empty() {
            return Err(CliError::usage("Every rule needs a name."));
        }
        if rule.conditions.is_empty() || rule.then.is_empty() {
            return Err(CliError::usage(format!(
                "The rule \"{}\" needs at least one condition and one action.",
                rule.name
            )));
        }
    }
    ctx.mail()?.save_rules(rules)?;
    match ctx.mode {
        Mode::Json => json_line(&serde_json::json!({ "saved": rules.len() })),
        Mode::Plain => println!("{}", rules.len()),
        Mode::Human => println!(
            "{} Saved {}.",
            ctx.style.green("✓"),
            output::count(rules.len(), "rule", "rules")
        ),
    }
    Ok(())
}

fn list(ctx: &mut Ctx) -> Result<()> {
    let rules = ctx.mail()?.rules();
    match ctx.mode {
        Mode::Json => {
            for rule in &rules {
                json_line(rule);
            }
        }
        Mode::Plain => {
            for rule in &rules {
                println!(
                    "{}\t{}\t{}\t{}",
                    field(&rule.name),
                    if rule.enabled { "on" } else { "off" },
                    field(&when(rule)),
                    field(&then(rule))
                );
            }
        }
        Mode::Human => {
            if rules.is_empty() {
                println!("No rules.");
                println!("{}", ctx.style.dim("Write some with `mm rules edit`."));
                return Ok(());
            }
            let rows: Vec<Vec<String>> = rules
                .iter()
                .map(|r| {
                    let name = clean(&r.name, false);
                    vec![
                        if r.enabled {
                            ctx.style.bold(&name)
                        } else {
                            ctx.style.dim(&name)
                        },
                        if r.enabled {
                            "on".into()
                        } else {
                            ctx.style.dim("off")
                        },
                        clean(&when(r), false),
                        clean(&then(r), false),
                    ]
                })
                .collect();
            print!(
                "{}",
                output::table(ctx.style, &["RULE", "ON", "WHEN", "THEN"], &rows)
            );
        }
    }
    Ok(())
}

fn when(rule: &Rule) -> String {
    let one = |c: &Condition| {
        let field = match c.field {
            Field::From => "from",
            Field::To => "to",
            Field::Subject => "subject",
            Field::Body => "body",
            Field::List => "list",
        };
        let test = match c.test {
            Test::Contains => "contains",
            Test::Is => "is",
            Test::StartsWith => "starts with",
            Test::EndsWith => "ends with",
        };
        format!("{field} {test} \"{}\"", c.value)
    };
    let joined = rule
        .conditions
        .iter()
        .map(one)
        .collect::<Vec<_>>()
        .join(if rule.all { " and " } else { " or " });
    match &rule.account {
        Some(account) => format!("{joined} (in {account})"),
        None => joined,
    }
}

fn then(rule: &Rule) -> String {
    rule.then
        .iter()
        .map(|t| match t {
            Then::MarkRead => "mark read".to_string(),
            Then::Star => "star".into(),
            Then::Archive => "archive".into(),
            Then::Trash => "trash".into(),
            Then::Junk => "junk".into(),
            Then::MoveTo { mailbox } => format!("move to {mailbox}"),
            Then::Label { label } => format!("label {label}"),
        })
        .collect::<Vec<_>>()
        .join(", ")
}
