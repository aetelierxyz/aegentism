use std::collections::{BTreeMap, BTreeSet};

use aegent_mm_core::params::Instance;
use aegent_mm_core::program::Program;
use aegent_mm_core::run::{Applied, Observation, Run, Wallet};
use aegent_mm_core::start::Precondition;
use aegent_mm_core::state::{Exit, Phase, PhaseError};
use aegent_mm_core::step::StepError;
use aegent_mm_core::stop::ClosingAction;
use aegent_mm_core::{Event, EventKind, Prices, Side};
use rust_decimal::Decimal;

use crate::ids::ClientIds;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaceOrder {
    pub client_id: String,
    pub level: u32,
    pub side: Side,
    pub quantity: Decimal,
    pub price: Decimal,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClosingOrder {
    pub client_id: String,
    pub side: Side,
    pub quantity: Decimal,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Place(PlaceOrder),
    PlaceBackstop {
        client_id: String,
        side: Side,
        trigger: Decimal,
    },
    CancelBackstop {
        client_id: String,
    },
    Close(Exit),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fact {
    Acknowledged,
    Trade {
        trade_id: Option<u64>,
        quantity: Decimal,
        price: Decimal,
        fee: Decimal,
        maker: bool,
    },
    Gone,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderFact {
    pub time_ms: u64,
    pub client_id: String,
    pub fact: Fact,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackstopFact {
    Acknowledged,
    Gone,
    Refused,
    Triggered,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Backstop {
    Absent,
    Sent {
        client_id: String,
        side: Side,
        trigger: Decimal,
    },
    Resting {
        client_id: String,
        side: Side,
        trigger: Decimal,
    },
    Refused {
        client_id: String,
        side: Side,
        at_ms: u64,
    },
}

impl Backstop {
    pub fn client_id(&self) -> Option<&str> {
        match self {
            Backstop::Sent { client_id, .. } | Backstop::Resting { client_id, .. } => {
                Some(client_id.as_str())
            }
            Backstop::Absent | Backstop::Refused { .. } => None,
        }
    }

    pub fn trigger(&self) -> Option<Decimal> {
        match self {
            Backstop::Resting { trigger, .. } => Some(*trigger),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub time_ms: u64,
    pub error: StepError,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Engine {
    run: Run,
    ids: ClientIds,
    balance_at_start: Decimal,
    resting: BTreeMap<String, u32>,
    unacknowledged: BTreeSet<String>,
    seen_trades: BTreeSet<u64>,
    backstop_enabled: bool,
    backstop: Backstop,
    closing: Option<ClosingOrder>,
    canceling: bool,
    exit_reported: bool,
    stream_lost_since_ms: Option<u64>,
    account_mismatches: u32,
    refusals: Vec<Refusal>,
}

pub const ACCOUNT_MISMATCH_LIMIT: u32 = 2;
pub const BACKSTOP_RETRY_MS: u64 = 10_000;

pub fn places_nearest_first(commands: Vec<Command>, empty_level: u32) -> Vec<Command> {
    let (mut places, mut ordered): (Vec<Command>, Vec<Command>) = commands
        .into_iter()
        .partition(|command| matches!(command, Command::Place(_)));
    places.sort_by_key(|command| match command {
        Command::Place(order) => order.level.abs_diff(empty_level),
        _ => 0,
    });
    ordered.extend(places);
    ordered
}

fn nearest_first(orders: &mut [PlaceOrder], empty_level: u32) {
    orders.sort_by_key(|order| order.level.abs_diff(empty_level));
}

impl Engine {
    pub fn start(
        instance: Instance,
        program: Program,
        prices: Prices,
        time_ms: u64,
        wallet_balance: Decimal,
        backstop_enabled: bool,
    ) -> Result<(Engine, Vec<Command>), Vec<Precondition>> {
        let run = Run::start(instance, program, prices, time_ms, wallet_balance)?;
        let mut ids = ClientIds::new(time_ms);
        let mut resting = BTreeMap::new();
        let mut unacknowledged = BTreeSet::new();
        let mut orders: Vec<PlaceOrder> = run
            .quote()
            .into_iter()
            .map(|order| PlaceOrder {
                client_id: ids.grid(order.level),
                level: order.level,
                side: order.side,
                quantity: order.quantity,
                price: order.price,
            })
            .collect();
        nearest_first(&mut orders, run.state().empty_level());
        for order in &orders {
            resting.insert(order.client_id.clone(), order.level);
            unacknowledged.insert(order.client_id.clone());
        }
        let engine = Engine {
            run,
            ids,
            balance_at_start: wallet_balance,
            resting,
            unacknowledged,
            seen_trades: BTreeSet::new(),
            backstop_enabled,
            backstop: Backstop::Absent,
            closing: None,
            canceling: false,
            exit_reported: false,
            stream_lost_since_ms: None,
            account_mismatches: 0,
            refusals: Vec::new(),
        };
        Ok((engine, orders.into_iter().map(Command::Place).collect()))
    }

    pub fn run(&self) -> &Run {
        &self.run
    }

    pub fn ids(&self) -> &ClientIds {
        &self.ids
    }

    pub fn backstop(&self) -> &Backstop {
        &self.backstop
    }

    pub fn backstop_enabled(&self) -> bool {
        self.backstop_enabled
    }

    pub fn resting(&self) -> &BTreeMap<String, u32> {
        &self.resting
    }

    pub fn unacknowledged(&self) -> usize {
        self.unacknowledged.len()
    }

    pub fn closing(&self) -> Option<&ClosingOrder> {
        self.closing.as_ref()
    }

    pub fn is_canceling(&self) -> bool {
        self.canceling
    }

    pub fn stream_lost_since_ms(&self) -> Option<u64> {
        self.stream_lost_since_ms
    }

    pub fn take_refusals(&mut self) -> Vec<Refusal> {
        std::mem::take(&mut self.refusals)
    }

    pub fn wallet(&self) -> Wallet {
        Wallet::RunOnly {
            balance_at_start: self.balance_at_start,
        }
    }

    pub fn wallet_value(&self) -> Decimal {
        self.run.wallet_value(&self.wallet())
    }

    pub fn position_unprotected(&self) -> bool {
        self.backstop_enabled
            && self.run.state().is_live()
            && !self.run.position().is_zero()
            && self.run.backstops().required(self.run.position()).is_some()
            && !matches!(self.backstop, Backstop::Resting { .. })
    }

    fn observation(&self) -> Observation {
        Observation {
            wallet: self.wallet(),
            stream_lost_since_ms: self.stream_lost_since_ms,
        }
    }

    fn apply(&mut self, event: Event) -> Option<Applied> {
        let observation = self.observation();
        match self.run.apply(&event, &observation) {
            Ok(applied) => Some(applied),
            Err(error) => {
                self.refusals.push(Refusal {
                    time_ms: event.time_ms,
                    error,
                });
                None
            }
        }
    }

    fn report_exit(&mut self, applied: Option<Applied>, commands: &mut Vec<Command>) {
        if self.exit_reported {
            return;
        }
        if let Some(exit) = applied.and_then(|applied| applied.exit) {
            self.exit_reported = true;
            commands.push(Command::Close(exit));
        }
    }

    fn fresh(&mut self, trade_id: Option<u64>) -> bool {
        match trade_id {
            Some(id) => self.seen_trades.insert(id),
            None => true,
        }
    }

    fn settle_start(&mut self) {
        if self.unacknowledged.is_empty() && self.run.state().phase() == Phase::Init {
            let _ = self.run.acknowledge_start();
        }
    }

    pub fn observe_stream(&mut self, lost_since_ms: Option<u64>) {
        self.stream_lost_since_ms = match (self.stream_lost_since_ms, lost_since_ms) {
            (Some(earlier), Some(_)) => Some(earlier),
            (_, other) => other,
        };
    }

    pub fn on_order(&mut self, order: OrderFact) -> Vec<Command> {
        let mut commands = Vec::new();
        if let Some(closing) = self.closing.clone()
            && closing.client_id == order.client_id
        {
            if let Fact::Trade {
                trade_id,
                quantity,
                price,
                fee,
                ..
            } = order.fact
                && self.fresh(trade_id)
            {
                self.apply(Event::at(
                    order.time_ms,
                    EventKind::Close {
                        side: closing.side,
                        quantity,
                        price,
                        fee,
                    },
                ));
            }
            return commands;
        }
        let Some(level) = self.resting.get(&order.client_id).copied() else {
            if self.ids.owns(&order.client_id) {
                return commands;
            }
            return self.on_foreign(order.time_ms);
        };
        match order.fact {
            Fact::Acknowledged => {
                self.unacknowledged.remove(&order.client_id);
                self.settle_start();
            }
            Fact::Trade {
                trade_id,
                quantity,
                price,
                fee,
                maker,
            } => {
                if !self.fresh(trade_id) {
                    return commands;
                }
                let applied = self.apply(Event::at(
                    order.time_ms,
                    EventKind::Trade {
                        level,
                        quantity,
                        price,
                        fee,
                        maker,
                    },
                ));
                if let Some(applied) = &applied {
                    if applied.fill.is_some() {
                        self.resting.remove(&order.client_id);
                        self.unacknowledged.remove(&order.client_id);
                        self.settle_start();
                    }
                    if let Some(next) = &applied.send {
                        let client_id = self.ids.grid(next.level);
                        self.resting.insert(client_id.clone(), next.level);
                        commands.push(Command::Place(PlaceOrder {
                            client_id,
                            level: next.level,
                            side: next.side,
                            quantity: next.quantity,
                            price: next.price,
                        }));
                    }
                }
                self.report_exit(applied, &mut commands);
            }
            Fact::Gone => {
                self.resting.remove(&order.client_id);
                self.unacknowledged.remove(&order.client_id);
                if self.canceling {
                    return commands;
                }
                let applied = self.apply(Event::at(order.time_ms, EventKind::Reject { level }));
                self.report_exit(applied, &mut commands);
            }
        }
        commands
    }

    pub fn on_place_refused(&mut self, time_ms: u64, client_id: &str) -> Vec<Command> {
        let mut commands = Vec::new();
        let Some(level) = self.resting.remove(client_id) else {
            return commands;
        };
        self.unacknowledged.remove(client_id);
        let applied = self.apply(Event::at(time_ms, EventKind::Reject { level }));
        self.report_exit(applied, &mut commands);
        commands
    }

    pub fn on_foreign(&mut self, time_ms: u64) -> Vec<Command> {
        let mut commands = Vec::new();
        let level = self.run.state().empty_level();
        let applied = self.apply(Event::at(time_ms, EventKind::Reject { level }));
        self.report_exit(applied, &mut commands);
        commands
    }

    pub fn on_account_position(&mut self, time_ms: u64, position: Decimal) -> Vec<Command> {
        if !self.run.state().is_live() || position == self.run.position() {
            self.account_mismatches = 0;
            return Vec::new();
        }
        self.account_mismatches += 1;
        if self.account_mismatches < ACCOUNT_MISMATCH_LIMIT {
            return Vec::new();
        }
        self.on_foreign(time_ms)
    }

    pub fn on_prices(&mut self, time_ms: u64, prices: Prices) -> Vec<Command> {
        let mut commands = Vec::new();
        let applied = self.apply(Event::at(time_ms, EventKind::Price(prices)));
        self.report_exit(applied, &mut commands);
        commands
    }

    pub fn on_tick(&mut self, time_ms: u64) -> Vec<Command> {
        let mut commands = Vec::new();
        let applied = self.apply(Event::at(time_ms, EventKind::Tick));
        self.report_exit(applied, &mut commands);
        self.maintain_backstop(time_ms, &mut commands);
        commands
    }

    pub fn on_funding(&mut self, time_ms: u64, amount: Decimal) -> Vec<Command> {
        let mut commands = Vec::new();
        let applied = self.apply(Event::at(time_ms, EventKind::Funding { amount }));
        self.report_exit(applied, &mut commands);
        commands
    }

    pub fn on_stop(&mut self, time_ms: u64, keep: bool) -> Vec<Command> {
        let mut commands = Vec::new();
        let applied = self.apply(Event::at(time_ms, EventKind::Command { keep }));
        self.report_exit(applied, &mut commands);
        commands
    }

    fn maintain_backstop(&mut self, time_ms: u64, commands: &mut Vec<Command>) {
        if !self.backstop_enabled || !self.run.state().is_live() {
            return;
        }
        let wanted = self.run.backstops().required(self.run.position());
        let current = self.backstop.clone();
        match (current, wanted) {
            (Backstop::Absent, Some(order)) => {
                let client_id = self.ids.backstop();
                self.backstop = Backstop::Sent {
                    client_id: client_id.clone(),
                    side: order.side,
                    trigger: order.trigger,
                };
                commands.push(Command::PlaceBackstop {
                    client_id,
                    side: order.side,
                    trigger: order.trigger,
                });
            }
            (
                Backstop::Sent {
                    client_id, side, ..
                }
                | Backstop::Resting {
                    client_id, side, ..
                },
                wanted,
            ) if wanted.is_none_or(|order| order.side != side) => {
                self.backstop = Backstop::Absent;
                commands.push(Command::CancelBackstop { client_id });
            }
            (
                Backstop::Refused {
                    client_id, side, ..
                },
                wanted,
            ) if wanted.is_none_or(|order| order.side != side) => {
                self.backstop = Backstop::Absent;
                commands.push(Command::CancelBackstop { client_id });
            }
            (
                Backstop::Refused {
                    client_id: refused,
                    at_ms,
                    ..
                },
                Some(order),
            ) if time_ms.saturating_sub(at_ms) >= BACKSTOP_RETRY_MS => {
                commands.push(Command::CancelBackstop { client_id: refused });
                let client_id = self.ids.backstop();
                self.backstop = Backstop::Sent {
                    client_id: client_id.clone(),
                    side: order.side,
                    trigger: order.trigger,
                };
                commands.push(Command::PlaceBackstop {
                    client_id,
                    side: order.side,
                    trigger: order.trigger,
                });
            }
            _ => {}
        }
    }

    pub fn on_backstop(
        &mut self,
        time_ms: u64,
        client_id: &str,
        fact: BackstopFact,
    ) -> Vec<Command> {
        let mut commands = Vec::new();
        if self.backstop.client_id() != Some(client_id) {
            return commands;
        }
        match (fact, self.backstop.clone()) {
            (
                BackstopFact::Acknowledged,
                Backstop::Sent {
                    client_id,
                    side,
                    trigger,
                },
            ) => {
                self.backstop = Backstop::Resting {
                    client_id,
                    side,
                    trigger,
                };
            }
            (BackstopFact::Gone, _) => self.backstop = Backstop::Absent,
            (
                BackstopFact::Refused,
                Backstop::Sent {
                    client_id, side, ..
                }
                | Backstop::Resting {
                    client_id, side, ..
                },
            ) => {
                self.backstop = Backstop::Refused {
                    client_id,
                    side,
                    at_ms: time_ms,
                };
            }
            (BackstopFact::Triggered, _) => {
                let applied = self.apply(Event::at(time_ms, EventKind::Backstop));
                self.report_exit(applied, &mut commands);
            }
            _ => {}
        }
        commands
    }

    pub fn on_backstop_trade(
        &mut self,
        time_ms: u64,
        trade_id: Option<u64>,
        side: Side,
        quantity: Decimal,
        price: Decimal,
        fee: Decimal,
    ) -> Vec<Command> {
        let mut commands = Vec::new();
        if !self.fresh(trade_id) {
            return commands;
        }
        if self.run.state().is_live() {
            let applied = self.apply(Event::at(time_ms, EventKind::Backstop));
            self.report_exit(applied, &mut commands);
        }
        self.apply(Event::at(
            time_ms,
            EventKind::Close {
                side,
                quantity,
                price,
                fee,
            },
        ));
        commands
    }

    pub fn begin_cancel(&mut self) {
        self.canceling = true;
        self.backstop = Backstop::Absent;
    }

    pub fn closing_order(&mut self, account_position: Decimal) -> Option<ClosingOrder> {
        let order = self
            .run
            .closing_actions_for(account_position)
            .into_iter()
            .find_map(|action| match action {
                ClosingAction::ReduceOnlyMarketOrder { side, quantity } => Some((side, quantity)),
                _ => None,
            })
            .map(|(side, quantity)| ClosingOrder {
                client_id: self.ids.closing(),
                side,
                quantity,
            });
        self.closing = order.clone();
        order
    }

    pub fn position_must_be_zero(&self) -> bool {
        self.run
            .closing_actions_for(Decimal::ZERO)
            .contains(&ClosingAction::VerifyNoPosition)
    }

    pub fn confirm_closed(&mut self) -> Result<(), PhaseError> {
        self.run.confirm_closed()
    }
}
