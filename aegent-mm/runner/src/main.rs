use std::path::PathBuf;
use std::process::ExitCode;

use aegent_mm_runner::config::Settings;
use aegent_mm_runner::live::{Mode, Outcome, close_out, execute};

const USAGE: &str = "usage: aegent-mm check <settings.toml> | aegent-mm run <settings.toml> [--live] | aegent-mm close <settings.toml> [--live]";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    Execute(Mode),
    Close { live: bool },
}

fn arguments() -> Option<(Action, PathBuf)> {
    let mut args = std::env::args().skip(1);
    let command = args.next()?;
    let path = PathBuf::from(args.next()?);
    let rest: Vec<String> = args.collect();
    let live = match rest.as_slice() {
        [] => false,
        [flag] if flag == "--live" => true,
        _ => return None,
    };
    match (command.as_str(), live) {
        ("check", false) => Some((Action::Execute(Mode::Check), path)),
        ("run", live) => Some((Action::Execute(Mode::Run { live }), path)),
        ("close", live) => Some((Action::Close { live }, path)),
        _ => None,
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    let Some((action, path)) = arguments() else {
        eprintln!("{USAGE}");
        return ExitCode::from(64);
    };
    let settings = match Settings::load(&path) {
        Ok(settings) => settings,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::from(64);
        }
    };
    let outcome = match action {
        Action::Execute(mode) => execute(settings, mode).await,
        Action::Close { live } => close_out(settings, live).await,
    };
    match outcome {
        Ok(Outcome::Checked(plan)) => {
            println!(
                "{}",
                serde_json::to_string_pretty(&plan).unwrap_or_else(|_| plan.to_string())
            );
            let clear = plan["account_findings"]
                .as_array()
                .is_none_or(|found| found.is_empty());
            if clear {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            }
        }
        Ok(Outcome::Refused(reasons)) => {
            for reason in reasons {
                eprintln!("refused: {reason}");
            }
            ExitCode::from(1)
        }
        Ok(Outcome::Ended { reason, verified }) => {
            println!("ended by {reason}, closing verified: {verified}");
            if verified {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(2)
            }
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::from(1)
        }
    }
}
