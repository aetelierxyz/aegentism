use std::path::Path;

use aegent_mm_core::params::{Target, Trigger};
use aegent_mm_core::{Prices, reference};
use aegent_mm_runner::config::{ConfigError, Environment, OnSignal, QuantityRule, Settings};
use rust_decimal_macros::dec;

const EXAMPLE: &str = include_str!("../settings.example.toml");
const CONTAINER_EXAMPLE: &str = include_str!("../../container/settings.example.toml");

fn mid_at_sixty_four() -> Prices {
    Prices {
        last: dec!(64.01),
        mark: dec!(64.00),
        bid: dec!(63.99),
        ask: dec!(64.01),
    }
}

#[test]
fn the_example_settings_parse_and_give_the_grid_of_the_fourth_of_december() {
    let settings = Settings::parse(EXAMPLE).expect("valid settings");
    assert_eq!(settings.venue.environment, Environment::Demo);
    assert_eq!(settings.venue.symbol, "SOLUSDC");
    assert_eq!(settings.program.on_signal, OnSignal::Close);
    assert_eq!(settings.quantity_rule(), Ok(QuantityRule::Smallest));
    let theta = settings
        .theta(&reference::binding(), &mid_at_sixty_four())
        .expect("a ladder");
    assert_eq!(theta.lower, dec!(51.20));
    assert_eq!(theta.upper, dec!(76.80));
    assert_eq!(theta.grids, 20);
    assert_eq!(theta.quantity, dec!(0.10));
    assert_eq!(theta.take_profit, Some(Target::Roi(dec!(0.01))));
    assert_eq!(theta.stop_loss, None);
    assert_eq!(theta.trigger, Trigger::Last);
    assert!(theta.close_tp_sl && theta.close_risk);
    let program = settings.program().expect("valid program");
    assert_eq!(program.floor(), dec!(80));
    assert_eq!(settings.resources().leverage, 5);
}

#[test]
fn the_container_example_differs_from_the_example_only_in_its_paths() {
    let container = Settings::parse(CONTAINER_EXAMPLE).expect("valid settings");
    let example = Settings::parse(EXAMPLE).expect("valid settings");
    assert_eq!(container.venue.environment, Environment::Demo);
    assert_eq!(container.venue.symbol, example.venue.symbol);
    assert_eq!(container.venue.api_key_env, None);
    assert_eq!(container.venue.hmac_secret_env, None);
    assert_eq!(
        container.venue.api_key_file.as_deref(),
        Some(Path::new("/run/secrets/aegent_mm_api_key"))
    );
    assert_eq!(
        container.venue.hmac_secret_file.as_deref(),
        Some(Path::new("/run/secrets/aegent_mm_hmac_secret"))
    );
    assert_eq!(container.files.directory, Path::new("/var/lib/aegent-mm"));
    assert_eq!(container.status.listen.as_deref(), Some("0.0.0.0:8790"));
    assert_eq!(container.grid, example.grid);
    assert_eq!(container.resources, example.resources);
    assert_eq!(container.program, example.program);
}

#[test]
fn a_fixed_quantity_and_explicit_bounds_are_taken_as_given() {
    let text = EXAMPLE
        .replace("band = \"0.20\"", "lower = \"56\"\nupper = \"84\"")
        .replace("grids = 20", "grids = 40")
        .replace("quantity = \"smallest\"", "quantity = \"0.11\"");
    let settings = Settings::parse(&text).expect("valid settings");
    let theta = settings
        .theta(&reference::binding(), &mid_at_sixty_four())
        .expect("a ladder");
    assert_eq!(theta.lower, dec!(56));
    assert_eq!(theta.upper, dec!(84));
    assert_eq!(theta.quantity, dec!(0.11));
}

#[test]
fn settings_that_contradict_themselves_are_refused() {
    let cases = [
        (
            EXAMPLE.replace(
                "band = \"0.20\"",
                "band = \"0.20\"\nlower = \"56\"\nupper = \"84\"",
            ),
            ConfigError::RangeHasBandAndBounds,
        ),
        (
            EXAMPLE.replace("band = \"0.20\"\n", ""),
            ConfigError::RangeNeedsBandOrBounds,
        ),
        (
            EXAMPLE.replace("quantity = \"smallest\"", "quantity = \"some\""),
            ConfigError::QuantityUnreadable,
        ),
        (
            EXAMPLE.replace(
                "hmac_secret_env = \"AEGENT_MM_API_SECRET\"",
                "hmac_secret_env = \"AEGENT_MM_API_SECRET\"\ned25519_key_env = \"AEGENT_MM_KEY\"",
            ),
            ConfigError::OneKeySourceOnly,
        ),
        (
            EXAMPLE.replace("hmac_secret_env = \"AEGENT_MM_API_SECRET\"\n", ""),
            ConfigError::KeySourceMissing,
        ),
        (
            EXAMPLE.replace("symbol = \"SOLUSDC\"", "symbol = \"sol/usdc\""),
            ConfigError::SymbolNotPlain,
        ),
        (
            EXAMPLE.replace(
                "take_profit_roi = \"0.01\"",
                "take_profit_roi = \"0.01\"\ntake_profit = \"0.2\"",
            ),
            ConfigError::TwoTakeProfits,
        ),
    ];
    for (text, error) in cases {
        assert_eq!(Settings::parse(&text), Err(error));
    }
    assert!(matches!(
        Settings::parse(&EXAMPLE.replace("loss_cap = \"0.2\"", "loss_cap = \"1.2\"")),
        Err(ConfigError::Program(_))
    ));
    assert!(matches!(
        Settings::parse(&EXAMPLE.replace("grids = 20", "grids = 20\nunknown = 1")),
        Err(ConfigError::Malformed(_))
    ));
}

#[test]
fn a_band_too_narrow_for_the_tick_gives_no_ladder() {
    let text = EXAMPLE.replace("band = \"0.20\"", "band = \"0.00001\"");
    let settings = Settings::parse(&text).expect("valid settings");
    assert_eq!(
        settings.theta(&reference::binding(), &mid_at_sixty_four()),
        Err(ConfigError::BandGivesNoLadder)
    );
}
