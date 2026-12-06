use aegent_mm_core::Side;
use aegent_mm_core::program::Program;
use aegent_mm_runner::config::ConfigError;
use aegent_mm_runner::ids::ClientIds;
use aegent_mm_runner::journal::{CHECK_FILE, write_check};
use aegent_mm_runner::live::{Outcome, RunnerError, check_report, recovery_order, wallet_finding};
use rust_decimal_macros::dec;
use serde_json::{Value, json};

fn program() -> Program {
    Program::new(dec!(100), dec!(0.2), 60_000, 5_000, 10_000).expect("valid")
}

#[test]
fn a_wallet_below_the_floor_is_a_finding() {
    let found = wallet_finding(&program(), dec!(79.99)).expect("a finding");
    assert!(found.contains("79.99"));
    assert!(found.contains("80"));
}

#[test]
fn a_wallet_at_or_above_the_floor_is_no_finding() {
    assert_eq!(wallet_finding(&program(), dec!(80)), None);
    assert_eq!(wallet_finding(&program(), dec!(100)), None);
    assert_eq!(wallet_finding(&program(), dec!(200)), None);
}

#[test]
fn a_wallet_far_above_the_start_value_is_a_finding() {
    let found = wallet_finding(&program(), dec!(200.01)).expect("a finding");
    assert!(found.contains("more than twice the start value 100"));
    assert!(found.contains("120.01"));
    assert!(wallet_finding(&program(), dec!(5000)).is_some());
}

#[test]
fn the_check_report_names_each_outcome() {
    let checked = check_report(&Ok(Outcome::Checked(json!({ "symbol": "SOLUSDC" }))));
    assert_eq!(checked["outcome"], json!("checked"));
    assert_eq!(checked["plan"]["symbol"], json!("SOLUSDC"));

    let refused = check_report(&Ok(Outcome::Refused(vec![
        "a position is open".to_string(),
    ])));
    assert_eq!(refused["outcome"], json!("refused"));
    assert_eq!(refused["reasons"], json!(["a position is open"]));

    let failed = check_report(&Err(RunnerError::Config(ConfigError::Malformed(
        "missing field".to_string(),
    ))));
    assert_eq!(failed["outcome"], json!("error"));
    assert!(
        failed["error"]
            .as_str()
            .is_some_and(|text| text.contains("missing field"))
    );
}

#[test]
fn the_check_result_is_written_to_the_run_directory() {
    let directory = std::env::temp_dir().join(format!("aegent-mm-check-{}", std::process::id()));
    let report = json!({ "outcome": "refused", "reasons": ["the account cannot trade"] });
    write_check(&directory, &report).expect("written");
    let body = std::fs::read_to_string(directory.join(CHECK_FILE)).expect("read");
    let read: Value = serde_json::from_str(&body).expect("json");
    assert_eq!(read, report);
    std::fs::remove_dir_all(&directory).expect("removed");
}

#[test]
fn a_recovery_closes_the_position_it_finds() {
    let mut ids = ClientIds::new(1_796_485_000_000);
    assert_eq!(recovery_order(&mut ids, dec!(0)), None);
    let long = recovery_order(&mut ids, dec!(0.45)).expect("an order");
    assert_eq!((long.side, long.quantity), (Side::Sell, dec!(0.45)));
    let short = recovery_order(&mut ids, dec!(-1.3)).expect("an order");
    assert_eq!((short.side, short.quantity), (Side::Buy, dec!(1.3)));
    assert!(ids.owns(&long.client_id));
    assert_ne!(long.client_id, short.client_id);
}
