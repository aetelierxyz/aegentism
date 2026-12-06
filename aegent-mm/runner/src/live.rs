use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::time::Duration;

use aegent_mm_core::Side;
use aegent_mm_core::params::Instance;
use aegent_mm_core::program::{Checkpoint, Program, checkpoint, next_checkpoint_ms};
use aegent_mm_core::state::{Exit, PositionAtEnd, Reason};
use aegent_mm_core::stop::risk_ratio;
use aetelier_connect::framework::private::binance_usdm::events::{
    FuturesEvent, FuturesExecutionType,
};
use aetelier_connect::framework::private::binance_usdm::order::AlgoStatus;
use aetelier_connect::framework::private::binance_usdm::stream::{EventStream, StreamState};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};
use tokio::time::{Instant, MissedTickBehavior};

use crate::config::{ConfigError, Environment, OnSignal, Settings};
use crate::engine::{
    BackstopFact, ClosingOrder, Command, Engine, Fact, OrderFact, places_nearest_first,
};
use crate::ids::ClientIds;
use crate::journal::{self, Journal};
use crate::status::{self, Clocks, reason_name};
use crate::venue::{Placed, Venue, VenueError, from_venue};

pub const STREAM_START_WAIT: Duration = Duration::from_secs(15);
pub const PRICE_WAIT: Duration = Duration::from_millis(900);
pub const ACCOUNT_EVERY_MS: u64 = 5_000;
pub const RECONCILE_EVERY_MS: u64 = 60_000;
pub const CLOSE_ATTEMPTS: u32 = 10;
pub const CLOSE_EVENT_WAIT: Duration = Duration::from_millis(1_500);
pub const CLOSE_FILL_WAIT: Duration = Duration::from_secs(3);
pub const CLOSE_RETRY_WAIT: Duration = Duration::from_secs(2);
pub const FUNDING_REASON: &str = "FUNDING_FEE";
pub const STOP_MARKET: &str = "STOP_MARKET";
pub const RECOVERY: &str = "recovery";
pub const WALLET_EXCESS: Decimal = Decimal::TWO;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Check,
    Run { live: bool },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Checked(Value),
    Refused(Vec<String>),
    Ended { reason: String, verified: bool },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunnerError {
    Config(ConfigError),
    Venue(VenueError),
    Files(String),
}

impl fmt::Display for RunnerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(error) => write!(f, "settings: {error}"),
            Self::Venue(error) => write!(f, "venue: {error}"),
            Self::Files(error) => write!(f, "files: {error}"),
        }
    }
}

impl std::error::Error for RunnerError {}

impl From<ConfigError> for RunnerError {
    fn from(error: ConfigError) -> Self {
        Self::Config(error)
    }
}

impl From<VenueError> for RunnerError {
    fn from(error: VenueError) -> Self {
        Self::Venue(error)
    }
}

fn text(value: Decimal) -> String {
    value.normalize().to_string()
}

fn optional(value: Option<Decimal>) -> Value {
    value.map_or(Value::Null, |value| json!(text(value)))
}

fn side_name(side: Side) -> &'static str {
    match side {
        Side::Buy => "buy",
        Side::Sell => "sell",
    }
}

fn exit_view(exit: Exit) -> Value {
    json!({
        "reason": reason_name(exit.reason),
        "position": match exit.position {
            PositionAtEnd::Closed => "closed",
            PositionAtEnd::ClosedByExchange => "closed by the exchange",
            PositionAtEnd::Kept => "kept",
        },
    })
}

pub fn wallet_finding(program: &Program, wallet_balance: Decimal) -> Option<String> {
    if program.guard_holds(wallet_balance) {
        return Some(format!(
            "the wallet balance {} is below the floor {}: the guard would end the run at once",
            text(wallet_balance),
            text(program.floor())
        ));
    }
    (wallet_balance > program.start_value() * WALLET_EXCESS).then(|| {
        format!(
            "the wallet balance {} is more than twice the start value {}: the floor {} would leave {} at risk",
            text(wallet_balance),
            text(program.start_value()),
            text(program.floor()),
            text(wallet_balance - program.floor())
        )
    })
}

pub fn check_report(outcome: &Result<Outcome, RunnerError>) -> Value {
    match outcome {
        Ok(Outcome::Checked(plan)) => json!({ "outcome": "checked", "plan": plan }),
        Ok(Outcome::Refused(reasons)) => json!({ "outcome": "refused", "reasons": reasons }),
        Ok(Outcome::Ended { reason, verified }) => {
            json!({ "outcome": "ended", "reason": reason, "verified": verified })
        }
        Err(error) => json!({ "outcome": "error", "error": error.to_string() }),
    }
}

pub fn plan(
    settings: &Settings,
    engine: &Engine,
    commands: &[Command],
    wallet_balance: Decimal,
    findings: &[String],
) -> Value {
    let run = engine.run();
    let instance = run.instance();
    let binding = instance.binding();
    let prices = run.prices();
    let theta = instance.theta();
    let level = run.state().start_level();
    let orders: Vec<Value> = commands
        .iter()
        .filter_map(|command| match command {
            Command::Place(order) => Some(json!({
                "level": order.level,
                "side": side_name(order.side),
                "quantity": text(order.quantity),
                "price": text(order.price),
            })),
            _ => None,
        })
        .collect();
    json!({
        "symbol": binding.symbol,
        "environment": match settings.venue.environment {
            Environment::Demo => "demo",
            Environment::Production => "production",
        },
        "prices": {
            "last": text(prices.last),
            "mark": text(prices.mark),
            "bid": text(prices.bid),
            "ask": text(prices.ask),
        },
        "wallet_balance": text(wallet_balance),
        "binding": {
            "tick_size": text(binding.tick_size),
            "lot_step": text(binding.lot_step),
            "min_notional": text(binding.min_notional),
            "max_resting_orders": binding.max_resting_orders,
            "maker_fee": text(binding.maker_fee),
            "taker_fee": text(binding.taker_fee),
            "maintenance_margin_rate": text(binding.maintenance_margin_rate),
            "leverage_cap": binding.leverage_cap,
        },
        "theta": {
            "lower": text(theta.lower),
            "upper": text(theta.upper),
            "grids": theta.grids,
            "spacing": text(instance.spacing()),
            "quantity": text(theta.quantity),
            "take_profit": optional(instance.take_profit()),
            "stop_loss": optional(instance.stop_loss()),
            "stop_top": optional(theta.stop_top),
            "stop_bottom": optional(theta.stop_bottom),
            "close_tp_sl": theta.close_tp_sl,
            "close_risk": theta.close_risk,
        },
        "resources": {
            "margin": text(instance.margin()),
            "leverage": instance.resources().leverage,
        },
        "program": {
            "start_value": text(run.program().start_value()),
            "loss_cap": text(run.program().loss_cap()),
            "floor": text(run.program().floor()),
            "dead_man_ms": run.program().dead_man_ms(),
            "data_silence_ms": run.program().data_silence_ms(),
            "stream_loss_ms": run.program().stream_loss_ms(),
            "backstop": settings.program.backstop,
        },
        "start": {
            "price": text(run.start_price()),
            "level": level,
            "risk_ratio": optional(
                risk_ratio(instance, run.state(), prices.mark).map(|ratio| ratio.round_dp(4))
            ),
            "largest_long": text(instance.largest_long(level)),
            "largest_short": text(instance.largest_short(level)),
            "loss_at_lower_bound": text(instance.loss_at_lower_bound(level)),
            "loss_at_upper_bound": text(instance.loss_at_upper_bound(level)),
            "pair_profit": text(instance.pair_profit()),
        },
        "backstops": {
            "budget": text(run.backstops().budget),
            "sell_stop": optional(run.backstops().sell_stop),
            "buy_stop": text(run.backstops().buy_stop),
        },
        "orders": orders,
        "account_findings": findings,
    })
}

struct Live {
    settings: Settings,
    venue: Venue,
    engine: Engine,
    journal: Journal,
    order_ids: BTreeMap<u64, String>,
    trades_from_ms: u64,
    dead_man_renewed_ms: u64,
    account_read_ms: u64,
    reconciled_ms: u64,
    next_checkpoint_ms: u64,
    checkpoint: Option<Checkpoint>,
    notes: Vec<String>,
    pending_close: Option<Exit>,
    status: watch::Sender<String>,
}

impl Live {
    fn now(&self) -> u64 {
        self.venue.now_ms()
    }

    fn publish(&mut self) {
        let clocks = Clocks {
            now_ms: self.now(),
            dead_man_renewed_ms: self.dead_man_renewed_ms,
            attention_margin: self.settings.program.attention_margin,
            checkpoint: self.checkpoint,
            notes: self.notes.clone(),
        };
        let body = status::render(&status::build(&self.engine, &clocks));
        let _ = status::write_file(self.journal.directory(), &body);
        let _ = self.status.send(body);
    }

    fn note(&mut self, text: String) {
        if !self.notes.contains(&text) {
            self.notes.push(text);
        }
    }

    async fn execute(&mut self, commands: Vec<Command>) {
        let empty_level = self.engine.run().state().empty_level();
        let mut queue: VecDeque<Command> = places_nearest_first(commands, empty_level).into();
        while let Some(command) = queue.pop_front() {
            match command {
                Command::Place(order) => {
                    if !self.engine.run().state().is_live() {
                        continue;
                    }
                    let mark = self.engine.run().prices().mark;
                    let placed = self.venue.place(&order, mark).await;
                    let now = self.now();
                    self.journal.write(
                        now,
                        "order",
                        json!({
                            "client_id": order.client_id,
                            "level": order.level,
                            "side": side_name(order.side),
                            "quantity": text(order.quantity),
                            "price": text(order.price),
                            "outcome": format!("{placed:?}"),
                        }),
                    );
                    match placed {
                        Placed::Accepted { order_id } => {
                            if let Some(order_id) = order_id {
                                self.order_ids.insert(order_id, order.client_id.clone());
                            }
                            queue.extend(self.engine.on_order(OrderFact {
                                time_ms: now,
                                client_id: order.client_id,
                                fact: Fact::Acknowledged,
                            }));
                        }
                        Placed::Refused(_) | Placed::Unknown(_) => {
                            queue.extend(self.engine.on_place_refused(now, &order.client_id));
                        }
                    }
                }
                Command::PlaceBackstop {
                    client_id,
                    side,
                    trigger,
                } => {
                    let placed = self.venue.place_backstop(&client_id, side, trigger).await;
                    let now = self.now();
                    self.journal.write(
                        now,
                        "backstop",
                        json!({
                            "client_id": client_id,
                            "side": side_name(side),
                            "trigger": text(trigger),
                            "outcome": format!("{placed:?}"),
                        }),
                    );
                    let fact = match placed {
                        Ok(_) => BackstopFact::Acknowledged,
                        Err(_) => BackstopFact::Refused,
                    };
                    queue.extend(self.engine.on_backstop(now, &client_id, fact));
                }
                Command::CancelBackstop { client_id } => {
                    let _ = self.venue.cancel_backstop(&client_id).await;
                }
                Command::Close(exit) => {
                    self.pending_close = Some(exit);
                }
            }
        }
    }

    async fn on_event(&mut self, event: FuturesEvent) {
        let commands = self.absorb(event);
        self.execute(commands).await;
    }

    fn absorb(&mut self, event: FuturesEvent) -> Vec<Command> {
        let symbol = self.venue.symbol().to_string();
        let margin_asset = self.venue.margin_asset().to_string();
        match event {
            FuturesEvent::Order(update) if update.symbol == symbol => {
                self.order_ids
                    .insert(update.order_id, update.client_order_id.clone());
                let time_ms = update.event_time;
                let from_backstop = update.close_position == Some(true)
                    || update.orig_type.as_deref() == Some(STOP_MARKET);
                match update.execution_type {
                    FuturesExecutionType::Trade => {
                        let fee = match (&update.commission_asset, update.commission) {
                            (Some(asset), Some(fee)) if *asset == margin_asset => fee,
                            _ => Decimal::ZERO,
                        };
                        self.journal.write(
                            time_ms,
                            "fill",
                            json!({
                                "client_id": update.client_order_id,
                                "order_id": update.order_id,
                                "trade_id": update.trade_id,
                                "side": side_name(from_venue(update.side)),
                                "quantity": text(update.last_qty),
                                "price": text(update.last_price),
                                "fee": text(fee),
                                "fee_asset": update.commission_asset,
                                "maker": update.maker,
                                "backstop": from_backstop,
                            }),
                        );
                        if from_backstop {
                            self.engine.on_backstop_trade(
                                time_ms,
                                update.trade_id,
                                from_venue(update.side),
                                update.last_qty,
                                update.last_price,
                                fee,
                            )
                        } else {
                            self.engine.on_order(OrderFact {
                                time_ms,
                                client_id: update.client_order_id,
                                fact: Fact::Trade {
                                    trade_id: update.trade_id,
                                    quantity: update.last_qty,
                                    price: update.last_price,
                                    fee,
                                    maker: update.maker.unwrap_or(false),
                                },
                            })
                        }
                    }
                    FuturesExecutionType::New if !from_backstop => {
                        self.engine.on_order(OrderFact {
                            time_ms,
                            client_id: update.client_order_id,
                            fact: Fact::Acknowledged,
                        })
                    }
                    FuturesExecutionType::Canceled | FuturesExecutionType::Expired
                        if !from_backstop =>
                    {
                        self.engine.on_order(OrderFact {
                            time_ms,
                            client_id: update.client_order_id,
                            fact: Fact::Gone,
                        })
                    }
                    FuturesExecutionType::Calculated => {
                        self.note("the venue reduced the position itself".to_string());
                        self.engine.on_foreign(time_ms)
                    }
                    _ => Vec::new(),
                }
            }
            FuturesEvent::Algo(update) if update.symbol == symbol => {
                let fact = match update.status {
                    AlgoStatus::New => Some(BackstopFact::Acknowledged),
                    AlgoStatus::Canceled | AlgoStatus::Expired | AlgoStatus::Finished => {
                        Some(BackstopFact::Gone)
                    }
                    AlgoStatus::Rejected => Some(BackstopFact::Refused),
                    AlgoStatus::Triggering | AlgoStatus::Triggered => Some(BackstopFact::Triggered),
                    AlgoStatus::Other(_) => None,
                };
                self.journal.write(
                    update.event_time,
                    "backstop",
                    json!({
                        "client_id": update.client_algo_id,
                        "status": format!("{:?}", update.status),
                        "reject_reason": update.reject_reason,
                    }),
                );
                match fact {
                    Some(fact) => {
                        self.engine
                            .on_backstop(update.event_time, &update.client_algo_id, fact)
                    }
                    None => Vec::new(),
                }
            }
            FuturesEvent::Account(update) if update.reason.as_deref() == Some(FUNDING_REASON) => {
                let mut commands = Vec::new();
                for balance in &update.balances {
                    if balance.asset == margin_asset
                        && let Some(amount) = balance.balance_change
                    {
                        self.journal.write(
                            update.event_time,
                            "funding",
                            json!({ "amount": text(amount) }),
                        );
                        commands.extend(self.engine.on_funding(update.event_time, amount));
                    }
                }
                commands
            }
            FuturesEvent::MarginCall(call) => {
                self.journal
                    .write(call.event_time, "margin_call", json!({}));
                self.note("the venue sent a margin call".to_string());
                Vec::new()
            }
            FuturesEvent::Unread { name, error } => {
                let now = self.now();
                self.journal.write(
                    now,
                    "unread_event",
                    json!({ "name": name, "error": error.to_string() }),
                );
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    async fn reconcile(&mut self) {
        let trades = match self.venue.trades_since(self.trades_from_ms).await {
            Ok(trades) => trades,
            Err(error) => {
                let now = self.now();
                self.journal
                    .write(now, "reconcile_failed", json!({ "why": error.to_string() }));
                return;
            }
        };
        for trade in trades {
            let client_id = match self.order_ids.get(&trade.order_id) {
                Some(client_id) => client_id.clone(),
                None => match self.venue.client_id_of(trade.order_id).await {
                    Some(client_id) => {
                        self.order_ids.insert(trade.order_id, client_id.clone());
                        client_id
                    }
                    None => continue,
                },
            };
            self.trades_from_ms = self.trades_from_ms.max(trade.time_ms);
            let from_backstop = !self.engine.ids().owns(&client_id)
                && (self.engine.backstop().client_id().is_some()
                    || !self.engine.run().state().is_live());
            let commands = match (from_backstop, trade.side) {
                (true, Some(side)) => self.engine.on_backstop_trade(
                    trade.time_ms,
                    Some(trade.trade_id),
                    side,
                    trade.quantity,
                    trade.price,
                    trade.fee,
                ),
                _ => self.engine.on_order(OrderFact {
                    time_ms: trade.time_ms,
                    client_id,
                    fact: Fact::Trade {
                        trade_id: Some(trade.trade_id),
                        quantity: trade.quantity,
                        price: trade.price,
                        fee: trade.fee,
                        maker: trade.maker,
                    },
                }),
            };
            self.execute(commands).await;
        }
        if !self.engine.run().state().is_live() {
            return;
        }
        let Ok(open) = self.venue.open_orders().await else {
            return;
        };
        let open: BTreeSet<String> = open.into_iter().map(|order| order.client_id).collect();
        let missing: Vec<String> = self
            .engine
            .resting()
            .keys()
            .filter(|client_id| !open.contains(*client_id))
            .cloned()
            .collect();
        for client_id in missing {
            let now = self.now();
            let commands = self.engine.on_order(OrderFact {
                time_ms: now,
                client_id,
                fact: Fact::Gone,
            });
            self.execute(commands).await;
        }
        self.reconciled_ms = self.now();
    }

    async fn on_stream_state(&mut self, state: StreamState) {
        let now = self.now();
        self.journal
            .write(now, "stream", json!({ "state": format!("{state:?}") }));
        if state == StreamState::Live {
            self.engine.observe_stream(None);
            self.reconcile().await;
        } else {
            self.engine.observe_stream(Some(now));
        }
    }

    async fn on_tick(&mut self) {
        let now = self.now();
        if let Ok(Ok(prices)) = tokio::time::timeout(PRICE_WAIT, self.venue.prices()).await {
            let commands = self.engine.on_prices(now, prices);
            self.execute(commands).await;
        }
        let now = self.now();
        let commands = self.engine.on_tick(now);
        self.execute(commands).await;
        let program = *self.engine.run().program();
        if now.saturating_sub(self.dead_man_renewed_ms) >= program.dead_man_renewal_ms() {
            match self.venue.countdown(program.dead_man_ms()).await {
                Ok(()) => self.dead_man_renewed_ms = now,
                Err(error) => {
                    self.journal
                        .write(now, "dead_man_failed", json!({ "why": error.to_string() }));
                }
            }
        }
        if now.saturating_sub(self.account_read_ms) >= ACCOUNT_EVERY_MS {
            self.account_read_ms = now;
            if let Ok(account) = self.venue.account().await {
                let commands = self.engine.on_account_position(now, account.position);
                self.execute(commands).await;
            }
        }
        if now.saturating_sub(self.reconciled_ms) >= RECONCILE_EVERY_MS {
            self.reconciled_ms = now;
            self.reconcile().await;
        }
        if now >= self.next_checkpoint_ms {
            let taken = checkpoint(
                &program,
                self.next_checkpoint_ms,
                self.engine.wallet_value(),
            );
            self.journal.write(
                taken.time_ms,
                "checkpoint",
                json!({
                    "v": text(taken.wallet_value),
                    "at_or_above_start": taken.at_or_above_start,
                }),
            );
            self.checkpoint = Some(taken);
            self.next_checkpoint_ms = next_checkpoint_ms(now);
        }
        for refusal in self.engine.take_refusals() {
            self.journal.write(
                refusal.time_ms,
                "refused_event",
                json!({ "error": format!("{:?}", refusal.error) }),
            );
        }
        self.publish();
    }

    async fn on_stop(&mut self) {
        let now = self.now();
        let keep = self.settings.program.on_signal == OnSignal::Keep;
        self.journal
            .write(now, "stop_signal", json!({ "keep": keep }));
        let commands = self.engine.on_stop(now, keep);
        self.execute(commands).await;
    }

    async fn drain(&mut self, events: &mut mpsc::Receiver<FuturesEvent>, window: Duration) {
        let deadline = Instant::now() + window;
        while let Ok(Some(event)) = tokio::time::timeout_at(deadline, events.recv()).await {
            self.on_event(event).await;
        }
    }

    async fn close(&mut self, exit: Exit, events: &mut mpsc::Receiver<FuturesEvent>) -> bool {
        let now = self.now();
        self.journal.write(now, "exit", exit_view(exit));
        if exit.reason == Reason::Guard {
            let value = text(self.engine.wallet_value());
            let floor = text(self.engine.run().program().floor());
            let _ = self.journal.trip_guard(now, &value, &floor);
        }
        self.engine.begin_cancel();
        self.publish();
        let mut verified = false;
        for attempt in 0..CLOSE_ATTEMPTS {
            let clean = self.venue.sweep().await;
            self.drain(events, CLOSE_EVENT_WAIT).await;
            self.reconcile().await;
            let account = self.venue.account().await;
            let now = self.now();
            self.journal.write(
                now,
                "closing",
                json!({
                    "attempt": attempt,
                    "orders_gone": clean,
                    "position": account.as_ref().ok().map(|view| text(view.position)),
                }),
            );
            if let (true, Ok(view)) = (clean, account) {
                if !self.engine.position_must_be_zero() || view.position.is_zero() {
                    verified = true;
                    break;
                }
                if let Some(order) = self.engine.closing_order(view.position) {
                    let mark = self.engine.run().prices().mark;
                    let placed = self.venue.place_closing(&order, mark).await;
                    let now = self.now();
                    self.journal.write(
                        now,
                        "closing_order",
                        json!({
                            "client_id": order.client_id,
                            "side": side_name(order.side),
                            "quantity": text(order.quantity),
                            "outcome": format!("{placed:?}"),
                        }),
                    );
                    self.drain(events, CLOSE_FILL_WAIT).await;
                    continue;
                }
            }
            tokio::time::sleep(CLOSE_RETRY_WAIT).await;
        }
        let now = self.now();
        if verified {
            let _ = self.engine.confirm_closed();
            let _ = self.venue.countdown(0).await;
        } else {
            self.note("closing could not be verified: follow the by-hand procedure".to_string());
        }
        self.journal.write(
            now,
            "ended",
            json!({
                "exit": exit_view(exit),
                "verified": verified,
                "position": text(self.engine.run().position()),
                "v": text(self.engine.wallet_value()),
            }),
        );
        self.publish();
        verified
    }
}

async fn wait_live(stream: &EventStream) -> bool {
    let mut states = stream.state_changes();
    tokio::time::timeout(
        STREAM_START_WAIT,
        states.wait_for(|state| *state == StreamState::Live),
    )
    .await
    .is_ok_and(|reached| reached.is_ok())
}

pub fn recovery_order(ids: &mut ClientIds, position: Decimal) -> Option<ClosingOrder> {
    if position.is_zero() {
        return None;
    }
    Some(ClosingOrder {
        client_id: ids.closing(),
        side: if position > Decimal::ZERO {
            Side::Sell
        } else {
            Side::Buy
        },
        quantity: position.abs(),
    })
}

pub async fn close_out(settings: Settings, live: bool) -> Result<Outcome, RunnerError> {
    if !live && settings.venue.environment == Environment::Production {
        return Ok(Outcome::Refused(vec![
            "the settings name the production venue: add --live to cancel its orders and close its position"
                .to_string(),
        ]));
    }
    let journal = Journal::open(&settings.files.directory)
        .map_err(|error| RunnerError::Files(error.to_string()))?;
    let venue = Venue::connect(&settings.venue).await?;
    let mut ids = ClientIds::new(venue.now_ms());
    journal.write(venue.now_ms(), RECOVERY, json!({ "run": ids.prefix() }));
    let mut verified = false;
    for attempt in 0..CLOSE_ATTEMPTS {
        let clean = venue.sweep().await;
        let account = venue.account().await;
        journal.write(
            venue.now_ms(),
            "closing",
            json!({
                "attempt": attempt,
                "orders_gone": clean,
                "position": account.as_ref().ok().map(|view| text(view.position)),
            }),
        );
        if let (true, Ok(view)) = (clean, account) {
            let Some(order) = recovery_order(&mut ids, view.position) else {
                verified = true;
                break;
            };
            if let Ok(prices) = venue.prices().await {
                let placed = venue.place_closing(&order, prices.mark).await;
                journal.write(
                    venue.now_ms(),
                    "closing_order",
                    json!({
                        "client_id": order.client_id,
                        "side": side_name(order.side),
                        "quantity": text(order.quantity),
                        "outcome": format!("{placed:?}"),
                    }),
                );
                tokio::time::sleep(CLOSE_FILL_WAIT).await;
                continue;
            }
        }
        tokio::time::sleep(CLOSE_RETRY_WAIT).await;
    }
    if verified {
        let _ = venue.countdown(0).await;
    }
    journal.write(
        venue.now_ms(),
        "ended",
        json!({ "exit": { "reason": RECOVERY }, "verified": verified }),
    );
    venue.drain().await;
    Ok(Outcome::Ended {
        reason: RECOVERY.to_string(),
        verified,
    })
}

pub async fn execute(settings: Settings, mode: Mode) -> Result<Outcome, RunnerError> {
    let directory = settings.files.directory.clone();
    let outcome = attempt(settings, mode).await;
    if mode == Mode::Check {
        let _ = journal::write_check(&directory, &check_report(&outcome));
    }
    outcome
}

async fn attempt(settings: Settings, mode: Mode) -> Result<Outcome, RunnerError> {
    if let Mode::Run { live: false } = mode
        && settings.venue.environment == Environment::Production
    {
        return Ok(Outcome::Refused(vec![
            "the settings name the production venue: add --live to place real orders".to_string(),
        ]));
    }
    let journal = Journal::open(&settings.files.directory)
        .map_err(|error| RunnerError::Files(error.to_string()))?;
    if matches!(mode, Mode::Run { .. }) && journal.guard_tripped() {
        return Ok(Outcome::Refused(vec![format!(
            "the guard is tripped: remove {} to reset it",
            journal.guard_path().display()
        )]));
    }
    let venue = Venue::connect(&settings.venue).await?;
    let binding = venue.binding().await?;
    let prices = venue.prices().await?;
    let wallet_balance = venue.wallet_balance().await?;
    let mut findings = venue.account_findings(settings.resources.leverage).await?;
    let theta = settings.theta(&binding, &prices)?;
    let program = settings.program()?;
    findings.extend(wallet_finding(&program, wallet_balance));
    let instance =
        match Instance::admit(binding.clone(), theta, settings.resources(), wallet_balance) {
            Ok(instance) => instance,
            Err(found) => {
                venue.drain().await;
                return Ok(Outcome::Refused(
                    found
                        .into_iter()
                        .map(|reason| format!("inadmissible: {reason:?}"))
                        .chain(findings)
                        .collect(),
                ));
            }
        };
    let started_ms = venue.now_ms();
    let (engine, commands) = match Engine::start(
        instance,
        program,
        prices,
        started_ms,
        wallet_balance,
        settings.program.backstop,
    ) {
        Ok(started) => started,
        Err(found) => {
            venue.drain().await;
            return Ok(Outcome::Refused(
                found
                    .into_iter()
                    .map(|reason| format!("precondition: {reason:?}"))
                    .chain(findings)
                    .collect(),
            ));
        }
    };
    let plan = plan(&settings, &engine, &commands, wallet_balance, &findings);
    if mode == Mode::Check {
        venue.drain().await;
        return Ok(Outcome::Checked(plan));
    }
    if !findings.is_empty() {
        venue.drain().await;
        return Ok(Outcome::Refused(findings));
    }
    let (stream, mut events) = venue.subscribe();
    if !wait_live(&stream).await {
        let loss = stream.last_loss();
        stream.stop().await;
        venue.drain().await;
        return Ok(Outcome::Refused(vec![format!(
            "the account event stream did not go live: {loss:?}"
        )]));
    }
    if let Err(error) = venue.countdown(program.dead_man_ms()).await {
        stream.stop().await;
        venue.drain().await;
        return Ok(Outcome::Refused(vec![format!(
            "the dead-man switch could not be set: {error}"
        )]));
    }
    let run_tag = engine.ids().prefix().to_string();
    let record = json!({ "run": run_tag, "started_ms": started_ms, "plan": plan });
    let _ = journal.write_record(&run_tag, &record);
    journal.write(started_ms, "start", json!({ "run": run_tag }));
    let (status_tx, status_rx) = watch::channel("{}".to_string());
    if let Some(listen) = settings.status.listen.clone() {
        tokio::spawn(async move {
            let _ = status::serve(listen, status_rx).await;
        });
    }
    let mut live = Live {
        settings,
        venue,
        engine,
        journal,
        order_ids: BTreeMap::new(),
        trades_from_ms: started_ms,
        dead_man_renewed_ms: started_ms,
        account_read_ms: started_ms,
        reconciled_ms: started_ms,
        next_checkpoint_ms: next_checkpoint_ms(started_ms),
        checkpoint: None,
        notes: Vec::new(),
        pending_close: None,
        status: status_tx,
    };
    live.execute(commands).await;
    live.publish();
    let mut ticker = tokio::time::interval(Duration::from_secs(1));
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut states = stream.state_changes();
    let state_at_start = *states.borrow_and_update();
    if state_at_start != StreamState::Live {
        live.on_stream_state(state_at_start).await;
    }
    let mut interrupt = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())
        .map_err(|error| RunnerError::Files(error.to_string()))?;
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .map_err(|error| RunnerError::Files(error.to_string()))?;
    let exit = loop {
        if let Some(exit) = live.pending_close.take() {
            break exit;
        }
        tokio::select! {
            event = events.recv() => match event {
                Some(event) => {
                    let mut commands = live.absorb(event);
                    while let Ok(next) = events.try_recv() {
                        commands.extend(live.absorb(next));
                    }
                    live.execute(commands).await;
                }
                None => {
                    let now = live.now();
                    live.engine.observe_stream(Some(now));
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            },
            _ = ticker.tick() => live.on_tick().await,
            changed = states.changed() => {
                if changed.is_ok() {
                    let state = *states.borrow_and_update();
                    live.on_stream_state(state).await;
                }
            }
            _ = interrupt.recv() => live.on_stop().await,
            _ = terminate.recv() => live.on_stop().await,
        }
    };
    let verified = live.close(exit, &mut events).await;
    let ended_ms = live.now();
    let record = json!({
        "run": run_tag,
        "started_ms": started_ms,
        "ended_ms": ended_ms,
        "exit": exit_view(exit),
        "verified": verified,
        "plan": record["plan"],
    });
    let _ = live.journal.write_record(&run_tag, &record);
    stream.stop().await;
    live.venue.drain().await;
    Ok(Outcome::Ended {
        reason: reason_name(exit.reason).to_string(),
        verified,
    })
}
