use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;

use aegent_mm_core::params::{Resources, Target, Theta, Trigger};
use aegent_mm_core::preset;
use aegent_mm_core::program::{Program, ProgramError};
use aegent_mm_core::{Binding, Prices};
use rust_decimal::Decimal;
use serde::Deserialize;

pub const SMALLEST: &str = "smallest";
pub const VARIABLE_NAME_LIMIT: usize = 48;

pub fn is_variable_name(text: &str) -> bool {
    let mut letters = text.chars();
    let first = letters
        .next()
        .is_some_and(|letter| letter.is_ascii_uppercase() || letter == '_');
    first
        && text.len() <= VARIABLE_NAME_LIMIT
        && letters
            .all(|letter| letter.is_ascii_uppercase() || letter.is_ascii_digit() || letter == '_')
}

fn malformed(text: &str, error: &toml::de::Error) -> String {
    let line = error
        .span()
        .and_then(|span| text.get(..span.start))
        .map(|before| before.matches('\n').count() + 1);
    match line {
        Some(line) => format!("line {line}: {}", error.message()),
        None => error.message().to_string(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Environment {
    Demo,
    Production,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TriggerSetting {
    Last,
    Mark,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OnSignal {
    Close,
    Keep,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VenueSettings {
    pub environment: Environment,
    pub symbol: String,
    pub api_key_env: Option<String>,
    pub api_key_file: Option<PathBuf>,
    pub hmac_secret_env: Option<String>,
    pub hmac_secret_file: Option<PathBuf>,
    pub ed25519_key_env: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GridSettings {
    pub band: Option<Decimal>,
    pub lower: Option<Decimal>,
    pub upper: Option<Decimal>,
    pub grids: u32,
    pub quantity: String,
    pub take_profit: Option<Decimal>,
    pub take_profit_roi: Option<Decimal>,
    pub stop_loss: Option<Decimal>,
    pub stop_loss_roi: Option<Decimal>,
    pub stop_top: Option<Decimal>,
    pub stop_bottom: Option<Decimal>,
    pub trigger: Option<TriggerSetting>,
    pub close_tp_sl: Option<bool>,
    pub close_risk: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceSettings {
    pub margin: Decimal,
    pub leverage: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProgramSettings {
    pub start_value: Decimal,
    pub loss_cap: Decimal,
    pub dead_man_ms: u64,
    pub data_silence_ms: u64,
    pub stream_loss_ms: u64,
    pub backstop: bool,
    pub on_signal: OnSignal,
    pub attention_margin: Decimal,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileSettings {
    pub directory: PathBuf,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StatusSettings {
    pub listen: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub venue: VenueSettings,
    pub grid: GridSettings,
    pub resources: ResourceSettings,
    pub program: ProgramSettings,
    pub files: FileSettings,
    #[serde(default)]
    pub status: StatusSettings,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigError {
    Unreadable(String),
    Malformed(String),
    SymbolNotPlain,
    KeySourceMissing,
    OneKeySourceOnly,
    KeyFieldNotAName,
    RangeNeedsBandOrBounds,
    RangeHasBandAndBounds,
    BandGivesNoLadder,
    QuantityUnreadable,
    QuantityHasNoLowerBound,
    TwoTakeProfits,
    TwoStopLosses,
    Program(ProgramError),
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unreadable(why) => write!(f, "the settings file cannot be read: {why}"),
            Self::Malformed(why) => write!(f, "the settings file is malformed: {why}"),
            Self::SymbolNotPlain => f.write_str("the symbol holds characters outside A-Z and 0-9"),
            Self::KeySourceMissing => f.write_str(
                "name where the API key and its secret are read from: a variable or a file each",
            ),
            Self::OneKeySourceOnly => f.write_str(
                "name one source for the API key and one for its secret, of one key kind",
            ),
            Self::KeyFieldNotAName => f.write_str(
                "a field ending in _env takes the name of an environment variable in capital letters, digits and underscores, never the key itself",
            ),
            Self::RangeNeedsBandOrBounds => {
                f.write_str("give the range as a band, or as a lower and an upper bound")
            }
            Self::RangeHasBandAndBounds => {
                f.write_str("give the range as a band or as bounds, not both")
            }
            Self::BandGivesNoLadder => f.write_str("the band gives no ladder at this price"),
            Self::QuantityUnreadable => {
                f.write_str("the quantity is a number written as text, or \"smallest\"")
            }
            Self::QuantityHasNoLowerBound => {
                f.write_str("the smallest quantity needs a positive lower bound")
            }
            Self::TwoTakeProfits => {
                f.write_str("give the take-profit as an amount or as a return, not both")
            }
            Self::TwoStopLosses => {
                f.write_str("give the stop-loss as an amount or as a return, not both")
            }
            Self::Program(error) => write!(f, "program values: {error:?}"),
        }
    }
}

impl std::error::Error for ConfigError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuantityRule {
    Smallest,
    Fixed(Decimal),
}

impl Settings {
    pub fn parse(text: &str) -> Result<Settings, ConfigError> {
        let settings: Settings = toml::from_str(text)
            .map_err(|error| ConfigError::Malformed(malformed(text, &error)))?;
        settings.check()?;
        Ok(settings)
    }

    pub fn load(path: &std::path::Path) -> Result<Settings, ConfigError> {
        let text = std::fs::read_to_string(path)
            .map_err(|error| ConfigError::Unreadable(error.to_string()))?;
        Settings::parse(&text)
    }

    pub fn check(&self) -> Result<(), ConfigError> {
        let symbol = &self.venue.symbol;
        if symbol.is_empty()
            || !symbol
                .chars()
                .all(|letter| letter.is_ascii_uppercase() || letter.is_ascii_digit())
        {
            return Err(ConfigError::SymbolNotPlain);
        }
        let venue = &self.venue;
        let key_sources =
            usize::from(venue.api_key_env.is_some()) + usize::from(venue.api_key_file.is_some());
        let secret_sources = usize::from(venue.hmac_secret_env.is_some())
            + usize::from(venue.hmac_secret_file.is_some())
            + usize::from(venue.ed25519_key_env.is_some());
        if key_sources == 0 || secret_sources == 0 {
            return Err(ConfigError::KeySourceMissing);
        }
        if key_sources > 1 || secret_sources > 1 {
            return Err(ConfigError::OneKeySourceOnly);
        }
        let names = [
            &venue.api_key_env,
            &venue.hmac_secret_env,
            &venue.ed25519_key_env,
        ];
        if names
            .into_iter()
            .flatten()
            .any(|name| !is_variable_name(name))
        {
            return Err(ConfigError::KeyFieldNotAName);
        }
        match (self.grid.band, self.grid.lower, self.grid.upper) {
            (Some(_), None, None) | (None, Some(_), Some(_)) => {}
            (Some(_), _, _) => return Err(ConfigError::RangeHasBandAndBounds),
            _ => return Err(ConfigError::RangeNeedsBandOrBounds),
        }
        self.quantity_rule()?;
        if self.grid.take_profit.is_some() && self.grid.take_profit_roi.is_some() {
            return Err(ConfigError::TwoTakeProfits);
        }
        if self.grid.stop_loss.is_some() && self.grid.stop_loss_roi.is_some() {
            return Err(ConfigError::TwoStopLosses);
        }
        self.program().map(|_| ())
    }

    pub fn quantity_rule(&self) -> Result<QuantityRule, ConfigError> {
        let text = self.grid.quantity.trim();
        if text == SMALLEST {
            return Ok(QuantityRule::Smallest);
        }
        Decimal::from_str(text)
            .map(QuantityRule::Fixed)
            .map_err(|_| ConfigError::QuantityUnreadable)
    }

    pub fn program(&self) -> Result<Program, ConfigError> {
        Program::new(
            self.program.start_value,
            self.program.loss_cap,
            self.program.dead_man_ms,
            self.program.data_silence_ms,
            self.program.stream_loss_ms,
        )
        .map_err(ConfigError::Program)
    }

    pub fn resources(&self) -> Resources {
        Resources {
            margin: self.resources.margin,
            leverage: self.resources.leverage,
        }
    }

    pub fn range(&self, binding: &Binding, prices: &Prices) -> Result<preset::Range, ConfigError> {
        match (self.grid.band, self.grid.lower, self.grid.upper) {
            (Some(band), _, _) => {
                let centre = (prices.bid + prices.ask) / Decimal::TWO;
                preset::band(centre, band, self.grid.grids, binding.tick_size)
                    .ok_or(ConfigError::BandGivesNoLadder)
            }
            (None, Some(lower), Some(upper)) if self.grid.grids > 0 => Ok(preset::Range {
                lower,
                upper,
                spacing: (upper - lower) / Decimal::from(self.grid.grids),
            }),
            _ => Err(ConfigError::RangeNeedsBandOrBounds),
        }
    }

    pub fn theta(&self, binding: &Binding, prices: &Prices) -> Result<Theta, ConfigError> {
        let range = self.range(binding, prices)?;
        let quantity = match self.quantity_rule()? {
            QuantityRule::Fixed(quantity) => quantity,
            QuantityRule::Smallest => preset::smallest_quantity(binding, range.lower)
                .ok_or(ConfigError::QuantityHasNoLowerBound)?,
        };
        let take_profit = self
            .grid
            .take_profit
            .map(Target::Amount)
            .or(self.grid.take_profit_roi.map(Target::Roi));
        let stop_loss = self
            .grid
            .stop_loss
            .map(Target::Amount)
            .or(self.grid.stop_loss_roi.map(Target::Roi));
        Ok(Theta {
            lower: range.lower,
            upper: range.upper,
            grids: self.grid.grids,
            quantity,
            take_profit,
            stop_loss,
            stop_top: self.grid.stop_top,
            stop_bottom: self.grid.stop_bottom,
            trigger: match self.grid.trigger {
                Some(TriggerSetting::Mark) => Trigger::Mark,
                _ => Trigger::Last,
            },
            close_tp_sl: self.grid.close_tp_sl.unwrap_or(true),
            close_risk: self.grid.close_risk.unwrap_or(true),
        })
    }
}
