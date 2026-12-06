use std::fmt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use aegent_mm_core::{Binding, Prices, Side};
use aetelier_connect::framework::private::binance_usdm::client::{FuturesClient, FuturesConfig};
use aetelier_connect::framework::private::binance_usdm::events::FuturesEvent;
use aetelier_connect::framework::private::binance_usdm::order::{
    AlgoKind, AlgoOrder, AlgoRef, AlgoSize, FuturesOrder, FuturesTimeInForce,
};
use aetelier_connect::framework::private::binance_usdm::stream::EventStream;
use aetelier_connect::framework::private::binance_usdm::symbol::FuturesFilters;
use aetelier_connect::framework::private::request::{HistoryQuery, OrderRef, Side as VenueSide};
use aetelier_connect::framework::private::session::{ApiFailure, OrderFailure};
use aetelier_connect::framework::private::sign::{KeyEnv, KeyKind, KeyMaterial};
use rust_decimal::Decimal;
use tokio::sync::mpsc;

use crate::config::{Environment, VenueSettings};
use crate::engine::{ClosingOrder, PlaceOrder};

pub const FUNDING_INTERVAL_MS: u64 = 28_800_000;
pub const NO_SUCH_ORDER: i64 = -2013;
pub const LIMITED_RETRIES: u8 = 3;
pub const THROTTLED: u16 = 429;
pub const THROTTLE_WAIT_MS: u64 = 500;
pub const KEY_FROM_FILE: &str = "AEGENT_MM_KEY_FROM_FILE";
pub const SECRET_FROM_FILE: &str = "AEGENT_MM_SECRET_FROM_FILE";
pub const OTHER_USERS: u32 = 0o077;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VenueError {
    Keys(String),
    Connect(String),
    Request { what: &'static str, why: String },
    Rules(&'static str),
}

impl fmt::Display for VenueError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Keys(why) => write!(f, "key material: {why}"),
            Self::Connect(why) => write!(f, "connection: {why}"),
            Self::Request { what, why } => write!(f, "{what}: {why}"),
            Self::Rules(what) => write!(f, "contract rules: {what}"),
        }
    }
}

impl std::error::Error for VenueError {}

fn request<T>(what: &'static str, outcome: Result<T, OrderFailure>) -> Result<T, VenueError> {
    outcome.map_err(|failure| VenueError::Request {
        what,
        why: failure.to_string(),
    })
}

fn home_relative(path: &Path) -> PathBuf {
    match (path.strip_prefix("~"), std::env::var_os("HOME")) {
        (Ok(rest), Some(home)) => PathBuf::from(home).join(rest),
        _ => path.to_path_buf(),
    }
}

pub fn read_key_file(path: &Path) -> Result<String, VenueError> {
    let path = home_relative(path);
    let shown = path.display();
    let unreadable = || VenueError::Keys(format!("the key file {shown} cannot be read"));
    let metadata = std::fs::metadata(&path).map_err(|_| unreadable())?;
    if metadata.permissions().mode() & OTHER_USERS != 0 {
        return Err(VenueError::Keys(format!(
            "the key file {shown} is open to other users: run chmod 600 on it"
        )));
    }
    let text = std::fs::read_to_string(&path).map_err(|_| unreadable())?;
    let value = text.trim();
    if value.is_empty() {
        return Err(VenueError::Keys(format!("the key file {shown} is empty")));
    }
    Ok(value.to_string())
}

pub fn key_material(settings: &VenueSettings) -> Result<KeyMaterial, VenueError> {
    let mut from_files: Vec<(&str, String)> = Vec::new();
    let api_key_env = match (&settings.api_key_env, &settings.api_key_file) {
        (Some(name), _) => name.clone(),
        (None, Some(path)) => {
            from_files.push((KEY_FROM_FILE, read_key_file(path)?));
            KEY_FROM_FILE.to_string()
        }
        (None, None) => {
            return Err(VenueError::Keys(
                "no source is named for the API key".to_string(),
            ));
        }
    };
    let hmac_secret_env = match (&settings.hmac_secret_env, &settings.hmac_secret_file) {
        (Some(name), _) => Some(name.clone()),
        (None, Some(path)) => {
            from_files.push((SECRET_FROM_FILE, read_key_file(path)?));
            Some(SECRET_FROM_FILE.to_string())
        }
        (None, None) => None,
    };
    let env = KeyEnv {
        api_key_env,
        hmac_secret_env,
        ed25519_key_env: settings.ed25519_key_env.clone(),
    };
    KeyMaterial::from_env(&env, |name| {
        from_files
            .iter()
            .find(|(known, _)| *known == name)
            .map(|(_, value)| value.clone())
            .or_else(|| std::env::var(name).ok())
    })
    .map_err(|error| VenueError::Keys(error.to_string()))
}

pub fn to_venue(side: Side) -> VenueSide {
    match side {
        Side::Buy => VenueSide::Buy,
        Side::Sell => VenueSide::Sell,
    }
}

pub fn from_venue(side: VenueSide) -> Side {
    match side {
        VenueSide::Buy => Side::Buy,
        VenueSide::Sell => Side::Sell,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Placed {
    Accepted { order_id: Option<u64> },
    Refused(String),
    Unknown(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountView {
    pub position: Decimal,
    pub entry_price: Option<Decimal>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VenueTrade {
    pub trade_id: u64,
    pub order_id: u64,
    pub time_ms: u64,
    pub side: Option<Side>,
    pub quantity: Decimal,
    pub price: Decimal,
    pub fee: Decimal,
    pub maker: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenOrder {
    pub order_id: u64,
    pub client_id: String,
}

pub struct Venue {
    client: FuturesClient,
    symbol: String,
    filters: FuturesFilters,
    margin_asset: String,
}

fn known_refusal(failure: &OrderFailure) -> bool {
    match failure {
        OrderFailure::Request(_) => true,
        OrderFailure::Api(api) => matches!(
            api,
            ApiFailure::Rejected(_)
                | ApiFailure::LogonRejected { .. }
                | ApiFailure::NotLoggedOn
                | ApiFailure::WrongKeyKind { .. }
                | ApiFailure::Draining
        ),
        OrderFailure::Parse(_) | OrderFailure::AcceptedUnread { .. } => false,
    }
}

fn limited(failure: &OrderFailure) -> Option<u64> {
    match failure {
        OrderFailure::Api(ApiFailure::Limited { wait_ms, .. }) => Some(*wait_ms),
        OrderFailure::Api(ApiFailure::Rejected(error)) if error.status == THROTTLED => {
            Some(THROTTLE_WAIT_MS)
        }
        _ => None,
    }
}

fn missing_order(failure: &OrderFailure) -> bool {
    matches!(
        failure,
        OrderFailure::Api(ApiFailure::Rejected(error)) if error.code == Some(NO_SUCH_ORDER)
    )
}

impl Venue {
    pub async fn connect(settings: &VenueSettings) -> Result<Venue, VenueError> {
        let material = key_material(settings)?;
        let key_kind = material.signer.kind();
        let config = match settings.environment {
            Environment::Demo => FuturesConfig::testnet(),
            Environment::Production => FuturesConfig::production(),
        };
        let client = FuturesClient::connect(config, material)
            .map_err(|failure| VenueError::Connect(failure.to_string()))?;
        client
            .sync_clock()
            .await
            .map_err(|failure| VenueError::Connect(failure.to_string()))?;
        if key_kind == KeyKind::Ed25519 {
            client
                .logon()
                .await
                .map_err(|failure| VenueError::Connect(failure.to_string()))?;
        }
        let rules = request("contract rules", client.symbol(&settings.symbol).await)?;
        if !rules.is_trading() {
            return Err(VenueError::Rules("the contract is not trading"));
        }
        if !rules.is_perpetual() {
            return Err(VenueError::Rules("the contract is not a perpetual"));
        }
        let margin_asset = rules
            .margin_asset
            .clone()
            .unwrap_or_else(|| rules.quote_asset.clone());
        Ok(Venue {
            client,
            symbol: settings.symbol.clone(),
            filters: rules.filters,
            margin_asset,
        })
    }

    pub fn symbol(&self) -> &str {
        &self.symbol
    }

    pub fn margin_asset(&self) -> &str {
        &self.margin_asset
    }

    pub fn now_ms(&self) -> u64 {
        self.client.venue_time_ms()
    }

    pub fn subscribe(&self) -> (EventStream, mpsc::Receiver<FuturesEvent>) {
        self.client.subscribe_events()
    }

    pub async fn binding(&self) -> Result<Binding, VenueError> {
        let tick_size = self
            .filters
            .price
            .as_ref()
            .map(|rule| rule.step)
            .ok_or(VenueError::Rules("no tick size"))?;
        let lot_step = self
            .filters
            .lot
            .as_ref()
            .map(|rule| rule.step)
            .ok_or(VenueError::Rules("no lot step"))?;
        let min_notional = self
            .filters
            .min_notional
            .ok_or(VenueError::Rules("no minimum notional"))?;
        let max_resting_orders = self
            .filters
            .max_num_orders
            .ok_or(VenueError::Rules("no order count limit"))?;
        let fees = request(
            "commission rate",
            self.client.commission_rate(&self.symbol).await,
        )?;
        let brackets = request(
            "leverage brackets",
            self.client.leverage_brackets(Some(&self.symbol)).await,
        )?;
        let first = brackets
            .first()
            .ok_or(VenueError::Rules("no leverage bracket"))?;
        let maintenance_margin_rate = first
            .brackets
            .iter()
            .min_by_key(|bracket| bracket.bracket)
            .map(|bracket| bracket.maint_margin_ratio)
            .ok_or(VenueError::Rules("no leverage bracket"))?;
        let leverage_cap = first
            .max_leverage()
            .ok_or(VenueError::Rules("no leverage cap"))?;
        let (price_band_up, price_band_down) = self
            .filters
            .percent_price
            .as_ref()
            .map_or((Decimal::ZERO, Decimal::ZERO), |band| (band.up, band.down));
        Ok(Binding {
            symbol: self.symbol.clone(),
            tick_size,
            lot_step,
            min_notional,
            max_resting_orders,
            maker_fee: fees.maker,
            taker_fee: fees.taker,
            maintenance_margin_rate,
            leverage_cap,
            price_band_up,
            price_band_down,
            funding_interval_ms: FUNDING_INTERVAL_MS,
        })
    }

    pub async fn account_findings(&self, leverage: u32) -> Result<Vec<String>, VenueError> {
        let mut found = Vec::new();
        let config = request("account configuration", self.client.account_config().await)?;
        if !config.can_trade {
            found.push("the account cannot trade".to_string());
        }
        if config.dual_side_position {
            found.push("the position mode is hedge, one-way is required".to_string());
        }
        if config.multi_assets_margin {
            found.push("the asset mode is multi-assets, single-asset is required".to_string());
        }
        let symbols = request(
            "symbol configuration",
            self.client.symbol_config(Some(&self.symbol)).await,
        )?;
        match symbols.first() {
            None => found.push("no symbol configuration was returned".to_string()),
            Some(symbol) => {
                if !symbol.is_cross() {
                    found.push("the margin mode is isolated, cross is required".to_string());
                }
                if symbol.leverage != leverage {
                    found.push(format!(
                        "the leverage on the symbol is {}, the settings say {leverage}",
                        symbol.leverage
                    ));
                }
            }
        }
        let positions = request("positions", self.client.positions(Some(&self.symbol)).await)?;
        if positions.iter().any(|position| !position.is_flat()) {
            found.push("a position is open on the symbol".to_string());
        }
        let orders = request(
            "open orders",
            self.client.open_orders(Some(&self.symbol)).await,
        )?;
        if !orders.is_empty() {
            found.push(format!("{} orders rest on the symbol", orders.len()));
        }
        let conditional = request(
            "open conditional orders",
            self.client.open_algo_orders(Some(&self.symbol)).await,
        )?;
        if !conditional.is_empty() {
            found.push(format!(
                "{} conditional orders rest on the symbol",
                conditional.len()
            ));
        }
        Ok(found)
    }

    pub async fn prices(&self) -> Result<Prices, VenueError> {
        let (last, book, mark) = tokio::join!(
            self.client.price(&self.symbol),
            self.client.book_ticker(&self.symbol),
            self.client.mark_price(&self.symbol)
        );
        let last = request("last price", last)?;
        let book = request("best bid and ask", book)?;
        let mark = request("mark price", mark)?;
        Ok(Prices {
            last: last.price,
            mark: mark.mark_price,
            bid: book.bid_price,
            ask: book.ask_price,
        })
    }

    pub async fn wallet_balance(&self) -> Result<Decimal, VenueError> {
        let balances = request("balances", self.client.balances().await)?;
        balances
            .iter()
            .find(|balance| balance.asset == self.margin_asset)
            .map(|balance| balance.balance)
            .ok_or(VenueError::Rules("no balance row for the margin asset"))
    }

    pub async fn account(&self) -> Result<AccountView, VenueError> {
        let positions = request("positions", self.client.positions(Some(&self.symbol)).await)?;
        let position = positions.iter().map(|row| row.position_amt).sum();
        let entry_price = positions
            .iter()
            .find(|row| !row.is_flat())
            .and_then(|row| row.entry_price);
        Ok(AccountView {
            position,
            entry_price,
        })
    }

    async fn resolve(&self, client_id: &str, why: String) -> Placed {
        let by = OrderRef::ClientId(client_id.to_string());
        match self.client.order_status(&self.symbol, &by).await {
            Ok(found) => Placed::Accepted {
                order_id: Some(found.order_id),
            },
            Err(failure) if missing_order(&failure) => Placed::Refused(why),
            Err(_) => Placed::Unknown(why),
        }
    }

    async fn send(
        &self,
        order: &FuturesOrder,
        client_id: &str,
        checked: bool,
        mark: Decimal,
    ) -> Placed {
        let filters = checked.then_some(&self.filters);
        let mut attempts = 0;
        loop {
            match self.client.place_order(order, filters, Some(mark)).await {
                Ok(report) => {
                    return Placed::Accepted {
                        order_id: Some(report.order_id),
                    };
                }
                Err(OrderFailure::AcceptedUnread { .. }) => {
                    return Placed::Accepted { order_id: None };
                }
                Err(failure) => {
                    if let Some(wait_ms) = limited(&failure)
                        && attempts < LIMITED_RETRIES
                    {
                        attempts += 1;
                        tokio::time::sleep(Duration::from_millis(wait_ms.clamp(50, 5_000))).await;
                        continue;
                    }
                    if known_refusal(&failure) || limited(&failure).is_some() {
                        return Placed::Refused(failure.to_string());
                    }
                    return self.resolve(client_id, failure.to_string()).await;
                }
            }
        }
    }

    pub async fn place(&self, order: &PlaceOrder, mark: Decimal) -> Placed {
        let request = FuturesOrder::limit(
            self.symbol.clone(),
            to_venue(order.side),
            order.quantity,
            order.price,
            FuturesTimeInForce::Gtc,
        )
        .with_client_order_id(order.client_id.clone());
        self.send(&request, &order.client_id, true, mark).await
    }

    pub async fn place_closing(&self, order: &ClosingOrder, mark: Decimal) -> Placed {
        let request =
            FuturesOrder::market(self.symbol.clone(), to_venue(order.side), order.quantity)
                .reducing()
                .with_client_order_id(order.client_id.clone());
        self.send(&request, &order.client_id, false, mark).await
    }

    pub async fn place_backstop(
        &self,
        client_id: &str,
        side: Side,
        trigger: Decimal,
    ) -> Result<u64, String> {
        let order = AlgoOrder::new(
            self.symbol.clone(),
            to_venue(side),
            AlgoKind::StopMarket {
                trigger_price: trigger,
            },
            AlgoSize::ClosePosition,
        )
        .on_mark_price()
        .with_client_algo_id(client_id.to_string());
        self.client
            .place_algo_order(&order)
            .await
            .map(|report| report.algo_id)
            .map_err(|failure| failure.to_string())
    }

    pub async fn cancel_backstop(&self, client_id: &str) -> Result<(), String> {
        self.client
            .cancel_algo_order(&AlgoRef::ClientId(client_id.to_string()))
            .await
            .map(|_| ())
            .map_err(|failure| failure.to_string())
    }

    pub async fn sweep(&self) -> bool {
        self.client.close_all_orders(&self.symbol).await.is_clean()
    }

    pub async fn open_orders(&self) -> Result<Vec<OpenOrder>, VenueError> {
        let orders = request(
            "open orders",
            self.client.open_orders(Some(&self.symbol)).await,
        )?;
        Ok(orders
            .into_iter()
            .map(|order| OpenOrder {
                order_id: order.order_id,
                client_id: order.client_order_id,
            })
            .collect())
    }

    pub async fn open_conditional_orders(&self) -> Result<usize, VenueError> {
        request(
            "open conditional orders",
            self.client.open_algo_orders(Some(&self.symbol)).await,
        )
        .map(|orders| orders.len())
    }

    pub async fn client_id_of(&self, order_id: u64) -> Option<String> {
        self.client
            .order_status(&self.symbol, &OrderRef::Id(order_id))
            .await
            .ok()
            .map(|order| order.client_order_id)
    }

    pub async fn trades_since(&self, start_ms: u64) -> Result<Vec<VenueTrade>, VenueError> {
        let query = HistoryQuery {
            start_time: Some(start_ms),
            limit: Some(1_000),
            ..HistoryQuery::default()
        };
        let trades = request(
            "account trades",
            self.client.user_trades(&self.symbol, None, &query).await,
        )?;
        let mut trades: Vec<VenueTrade> = trades
            .into_iter()
            .map(|trade| VenueTrade {
                trade_id: trade.id,
                order_id: trade.order_id,
                time_ms: trade.time,
                side: trade.side.map(from_venue),
                quantity: trade.qty,
                price: trade.price,
                fee: match (&trade.commission_asset, trade.commission) {
                    (Some(asset), Some(fee)) if *asset == self.margin_asset => fee,
                    _ => Decimal::ZERO,
                },
                maker: trade.maker,
            })
            .collect();
        trades.sort_by_key(|trade| (trade.time_ms, trade.trade_id));
        Ok(trades)
    }

    pub async fn countdown(&self, countdown_ms: u64) -> Result<(), VenueError> {
        request(
            "countdown cancel",
            self.client
                .countdown_cancel(&self.symbol, countdown_ms)
                .await,
        )
        .map(|_| ())
    }

    pub async fn drain(self) {
        self.client.drain().await;
    }
}
