use std::collections::BTreeMap;

use aegent_mm_core::params::{Instance, Resources, Theta};
use aegent_mm_core::preset;
use aegent_mm_core::program::Program;
use aegent_mm_core::state::{Exit, Phase, PositionAtEnd, Reason};
use aegent_mm_core::{Prices, Side, reference};
use aegent_mm_runner::engine::{
    BACKSTOP_RETRY_MS, Backstop, BackstopFact, Command, Engine, Fact, OrderFact, PlaceOrder,
    places_nearest_first,
};
use aegent_mm_runner::ids::{ClientIds, base36};
use aegent_mm_runner::journal::Journal;
use aegent_mm_runner::status::{self, Clocks};
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use serde_json::json;

const T0: u64 = 1_800_000_000_000;

fn instance() -> Instance {
    let range = preset::band(dec!(64.00), dec!(0.2), 20, dec!(0.01)).expect("a band");
    Instance::admit(
        reference::app_binding(),
        Theta::new(range.lower, range.upper, 20, dec!(0.11)),
        Resources {
            margin: dec!(20),
            leverage: 20,
        },
        dec!(100),
    )
    .expect("admissible")
}

fn program() -> Program {
    Program::new(dec!(100), dec!(0.2), 60_000, 5_000, 10_000).expect("valid")
}

fn places(commands: &[Command]) -> Vec<PlaceOrder> {
    commands
        .iter()
        .filter_map(|command| match command {
            Command::Place(order) => Some(order.clone()),
            _ => None,
        })
        .collect()
}

fn exits(commands: &[Command]) -> Vec<Exit> {
    commands
        .iter()
        .filter_map(|command| match command {
            Command::Close(exit) => Some(*exit),
            _ => None,
        })
        .collect()
}

struct Desk {
    engine: Engine,
    by_level: BTreeMap<u32, String>,
    clock: u64,
    trades: u64,
}

impl Desk {
    fn open(backstop: bool) -> (Desk, Vec<PlaceOrder>) {
        let (engine, commands) = Engine::start(
            instance(),
            program(),
            Prices::flat(dec!(64.00)),
            T0,
            dec!(100),
            backstop,
        )
        .expect("start preconditions hold");
        let orders = places(&commands);
        let by_level = orders
            .iter()
            .map(|order| (order.level, order.client_id.clone()))
            .collect();
        (
            Desk {
                engine,
                by_level,
                clock: T0,
                trades: 0,
            },
            orders,
        )
    }

    fn running(backstop: bool) -> Desk {
        let (mut desk, orders) = Desk::open(backstop);
        for order in orders {
            desk.acknowledge(&order.client_id);
        }
        assert_eq!(desk.engine.run().state().phase(), Phase::Run);
        desk
    }

    fn tick(&mut self) -> u64 {
        self.clock += 100;
        self.clock
    }

    fn acknowledge(&mut self, client_id: &str) -> Vec<Command> {
        let time_ms = self.tick();
        self.engine.on_order(OrderFact {
            time_ms,
            client_id: client_id.to_string(),
            fact: Fact::Acknowledged,
        })
    }

    fn fill(&mut self, level: u32) -> Vec<Command> {
        let client_id = self.by_level[&level].clone();
        let time_ms = self.tick();
        self.trades += 1;
        let commands = self.engine.on_order(OrderFact {
            time_ms,
            client_id,
            fact: Fact::Trade {
                trade_id: Some(self.trades),
                quantity: dec!(0.11),
                price: dec!(51.20) + dec!(1.28) * Decimal::from(level),
                fee: Decimal::ZERO,
                maker: true,
            },
        });
        for order in places(&commands) {
            self.by_level.insert(order.level, order.client_id.clone());
            self.acknowledge(&order.client_id);
        }
        commands
    }
}

#[test]
fn a_start_sends_every_order_of_the_quote_nearest_level_first() {
    let (desk, orders) = Desk::open(false);
    assert_eq!(orders.len(), 20);
    let levels: Vec<u32> = orders.iter().map(|order| order.level).collect();
    assert_eq!(&levels[..4], &[9, 11, 8, 12]);
    assert_eq!(&levels[18..], &[0, 20]);
    assert!(orders.iter().all(|order| order.quantity == dec!(0.11)));
    assert!(
        orders
            .iter()
            .all(|order| (order.level < 10) == (order.side == Side::Buy))
    );
    assert_eq!(orders[0].price, dec!(62.72));
    assert_eq!(orders[1].price, dec!(65.28));
    assert!(
        orders
            .iter()
            .all(|order| desk.engine.ids().owns(&order.client_id) && order.client_id.len() <= 36)
    );
    assert_eq!(desk.engine.run().state().phase(), Phase::Init);
    assert_eq!(desk.engine.unacknowledged(), 20);
}

#[test]
fn the_run_begins_when_every_start_order_is_acknowledged() {
    let (mut desk, orders) = Desk::open(false);
    for order in &orders[..19] {
        desk.acknowledge(&order.client_id);
    }
    assert_eq!(desk.engine.run().state().phase(), Phase::Init);
    desk.acknowledge(&orders[19].client_id);
    assert_eq!(desk.engine.run().state().phase(), Phase::Run);
    assert_eq!(desk.engine.unacknowledged(), 0);
}

#[test]
fn a_fill_sends_the_opposite_order_one_level_away() {
    let mut desk = Desk::running(false);
    let commands = desk.fill(9);
    let sent = places(&commands);
    assert_eq!(sent.len(), 1);
    assert_eq!(
        (sent[0].level, sent[0].side, sent[0].quantity, sent[0].price),
        (10, Side::Sell, dec!(0.11), dec!(64.00))
    );
    assert_eq!(desk.engine.run().position(), dec!(0.11));
    assert_eq!(desk.engine.resting().len(), 20);
    let back = desk.fill(10);
    let sent = places(&back);
    assert_eq!(
        (sent[0].level, sent[0].side, sent[0].price),
        (9, Side::Buy, dec!(62.72))
    );
    assert_eq!(desk.engine.run().position(), Decimal::ZERO);
    assert!(desk.engine.run().books_agree());
}

#[test]
fn a_trade_reported_twice_is_applied_once() {
    let mut desk = Desk::running(false);
    let client_id = desk.by_level[&9].clone();
    let fact = OrderFact {
        time_ms: T0 + 500,
        client_id,
        fact: Fact::Trade {
            trade_id: Some(77),
            quantity: dec!(0.05),
            price: dec!(62.72),
            fee: Decimal::ZERO,
            maker: true,
        },
    };
    desk.engine.on_order(fact.clone());
    desk.engine.on_order(fact);
    assert_eq!(desk.engine.run().position(), dec!(0.05));
    assert_eq!(desk.engine.run().state().ledger().trades().count(), 1);
}

#[test]
fn an_order_the_venue_removes_ends_the_run_by_failure() {
    let mut desk = Desk::running(false);
    let client_id = desk.by_level[&14].clone();
    let commands = desk.engine.on_order(OrderFact {
        time_ms: T0 + 900,
        client_id,
        fact: Fact::Gone,
    });
    assert_eq!(
        exits(&commands),
        vec![Exit {
            reason: Reason::Failure,
            position: PositionAtEnd::Closed,
        }]
    );
    assert_eq!(desk.engine.resting().len(), 19);
}

#[test]
fn a_refused_start_order_ends_the_run_by_failure() {
    let (mut desk, orders) = Desk::open(false);
    desk.acknowledge(&orders[0].client_id);
    let commands = desk.engine.on_place_refused(T0 + 300, &orders[1].client_id);
    assert_eq!(exits(&commands).len(), 1);
    assert_eq!(exits(&commands)[0].reason, Reason::Failure);
    assert!(!desk.engine.run().state().is_live());
    assert!(
        desk.engine
            .on_place_refused(T0 + 400, &orders[2].client_id)
            .is_empty()
    );
}

#[test]
fn an_order_that_is_not_the_programs_ends_the_run_by_failure() {
    let mut desk = Desk::running(false);
    let commands = desk.engine.on_order(OrderFact {
        time_ms: T0 + 700,
        client_id: "by-hand-1".to_string(),
        fact: Fact::Acknowledged,
    });
    assert_eq!(exits(&commands).len(), 1);
    assert_eq!(exits(&commands)[0].reason, Reason::Failure);
}

#[test]
fn a_late_report_for_a_completed_order_changes_nothing() {
    let mut desk = Desk::running(false);
    let completed = desk.by_level[&9].clone();
    desk.fill(9);
    let before = desk.engine.clone();
    let commands = desk.engine.on_order(OrderFact {
        time_ms: T0 + 5_000,
        client_id: completed,
        fact: Fact::Gone,
    });
    assert!(commands.is_empty());
    assert_eq!(desk.engine, before);
}

#[test]
fn the_account_position_must_disagree_twice_before_the_run_ends() {
    let mut desk = Desk::running(false);
    assert!(
        desk.engine
            .on_account_position(T0 + 1_000, dec!(0.11))
            .is_empty()
    );
    assert!(
        desk.engine
            .on_account_position(T0 + 2_000, Decimal::ZERO)
            .is_empty()
    );
    assert!(
        desk.engine
            .on_account_position(T0 + 3_000, dec!(0.11))
            .is_empty()
    );
    let commands = desk.engine.on_account_position(T0 + 4_000, dec!(0.11));
    assert_eq!(exits(&commands).len(), 1);
    assert_eq!(exits(&commands)[0].reason, Reason::Failure);
}

#[test]
fn the_backstop_follows_the_side_of_the_position() {
    let mut desk = Desk::running(true);
    assert!(desk.engine.on_tick(T0 + 1_000).is_empty());
    desk.fill(9);
    assert!(desk.engine.position_unprotected());
    let commands = desk.engine.on_tick(T0 + 2_000);
    let Some(Command::PlaceBackstop {
        client_id,
        side,
        trigger,
    }) = commands.first().cloned()
    else {
        panic!("a backstop order is wanted for the long position");
    };
    assert_eq!((side, trigger), (Side::Sell, dec!(38.78)));
    assert!(desk.engine.on_tick(T0 + 3_000).is_empty());
    desk.engine
        .on_backstop(T0 + 3_100, &client_id, BackstopFact::Acknowledged);
    assert_eq!(desk.engine.backstop().trigger(), Some(dec!(38.78)));
    assert!(!desk.engine.position_unprotected());
    desk.fill(10);
    assert_eq!(
        desk.engine.on_tick(T0 + 4_000),
        vec![Command::CancelBackstop { client_id }]
    );
    assert_eq!(desk.engine.backstop(), &Backstop::Absent);
    desk.fill(11);
    let commands = desk.engine.on_tick(T0 + 5_000);
    assert!(matches!(
        commands.first(),
        Some(Command::PlaceBackstop {
            side: Side::Buy,
            trigger,
            ..
        }) if *trigger == dec!(89.22)
    ));
}

#[test]
fn a_refused_backstop_is_sent_again_after_a_wait() {
    let mut desk = Desk::running(true);
    desk.fill(9);
    let commands = desk.engine.on_tick(T0 + 2_000);
    let Some(Command::PlaceBackstop { client_id, .. }) = commands.first().cloned() else {
        panic!("a backstop order is wanted");
    };
    desk.engine
        .on_backstop(T0 + 2_100, &client_id, BackstopFact::Refused);
    assert_eq!(
        desk.engine.backstop(),
        &Backstop::Refused {
            client_id: client_id.clone(),
            side: Side::Sell,
            at_ms: T0 + 2_100,
        }
    );
    assert!(desk.engine.position_unprotected());
    assert!(desk.engine.on_tick(T0 + 3_000).is_empty());
    desk.fill(8);
    assert!(desk.engine.on_tick(T0 + 4_000).is_empty());
    assert!(
        desk.engine
            .on_prices(T0 + 8_000, Prices::flat(dec!(61.50)))
            .is_empty()
    );
    assert!(
        desk.engine
            .on_tick(T0 + 2_100 + BACKSTOP_RETRY_MS - 1)
            .is_empty()
    );
    let commands = desk.engine.on_tick(T0 + 2_100 + BACKSTOP_RETRY_MS);
    assert_eq!(
        commands.first(),
        Some(&Command::CancelBackstop {
            client_id: client_id.clone()
        })
    );
    let Some(Command::PlaceBackstop {
        client_id: again,
        side,
        ..
    }) = commands.get(1).cloned()
    else {
        panic!("the backstop order is sent again");
    };
    assert_eq!(side, Side::Sell);
    assert_ne!(again, client_id);
    desk.engine
        .on_backstop(T0 + 13_000, &again, BackstopFact::Acknowledged);
    assert!(!desk.engine.position_unprotected());
}

#[test]
fn a_refused_backstop_is_dropped_when_the_position_changes_side() {
    let mut desk = Desk::running(true);
    desk.fill(9);
    let commands = desk.engine.on_tick(T0 + 2_000);
    let Some(Command::PlaceBackstop { client_id, .. }) = commands.first().cloned() else {
        panic!("a backstop order is wanted");
    };
    desk.engine
        .on_backstop(T0 + 2_100, &client_id, BackstopFact::Refused);
    desk.fill(10);
    assert_eq!(
        desk.engine.on_tick(T0 + 3_000),
        vec![Command::CancelBackstop { client_id }]
    );
    assert_eq!(desk.engine.backstop(), &Backstop::Absent);
}

#[test]
fn a_backstop_trade_ends_the_run_and_enters_the_ledger() {
    let mut desk = Desk::running(true);
    desk.fill(9);
    let commands = desk.engine.on_tick(T0 + 2_000);
    let Some(Command::PlaceBackstop { client_id, .. }) = commands.first().cloned() else {
        panic!("a backstop order is wanted");
    };
    desk.engine
        .on_backstop(T0 + 2_100, &client_id, BackstopFact::Acknowledged);
    let commands = desk
        .engine
        .on_backstop(T0 + 9_000, &client_id, BackstopFact::Triggered);
    assert_eq!(
        exits(&commands),
        vec![Exit {
            reason: Reason::Backstop,
            position: PositionAtEnd::ClosedByExchange,
        }]
    );
    let again = desk.engine.on_backstop_trade(
        T0 + 9_050,
        Some(900),
        Side::Sell,
        dec!(0.11),
        dec!(38.70),
        dec!(0.0017028),
    );
    assert!(again.is_empty());
    assert_eq!(desk.engine.run().position(), Decimal::ZERO);
    assert_eq!(desk.engine.run().state().ledger().closes().count(), 1);
    assert_eq!(desk.engine.closing_order(Decimal::ZERO), None);
    assert!(desk.engine.position_must_be_zero());
}

#[test]
fn a_fall_far_below_the_range_trips_the_guard() {
    let mut desk = Desk::running(false);
    for level in (0..10).rev() {
        assert!(exits(&desk.fill(level)).is_empty());
    }
    assert_eq!(desk.engine.run().position(), dec!(1.10));
    let commands = desk.engine.on_prices(T0 + 60_000, Prices::flat(dec!(30)));
    assert_eq!(
        exits(&commands),
        vec![Exit {
            reason: Reason::Guard,
            position: PositionAtEnd::Closed,
        }]
    );
    assert!(desk.engine.wallet_value() < dec!(80));
    assert!(
        desk.engine
            .on_prices(T0 + 61_000, Prices::flat(dec!(29)))
            .is_empty()
    );
}

#[test]
fn a_stop_closes_what_the_account_holds_and_ignores_its_own_cancels() {
    let mut desk = Desk::running(false);
    desk.fill(9);
    let commands = desk.engine.on_stop(T0 + 3_000, false);
    assert_eq!(
        exits(&commands),
        vec![Exit {
            reason: Reason::Command,
            position: PositionAtEnd::Closed,
        }]
    );
    desk.engine.begin_cancel();
    let resting: Vec<String> = desk.engine.resting().keys().cloned().collect();
    for client_id in resting {
        let commands = desk.engine.on_order(OrderFact {
            time_ms: T0 + 3_100,
            client_id,
            fact: Fact::Gone,
        });
        assert!(commands.is_empty());
    }
    assert!(desk.engine.resting().is_empty());
    let order = desk
        .engine
        .closing_order(dec!(0.11))
        .expect("the account holds a position");
    assert_eq!((order.side, order.quantity), (Side::Sell, dec!(0.11)));
    desk.engine.on_order(OrderFact {
        time_ms: T0 + 3_200,
        client_id: order.client_id,
        fact: Fact::Trade {
            trade_id: Some(500),
            quantity: dec!(0.11),
            price: dec!(63.90),
            fee: dec!(0.0028116),
            maker: false,
        },
    });
    assert_eq!(desk.engine.run().position(), Decimal::ZERO);
    assert_eq!(desk.engine.confirm_closed(), Ok(()));
    assert!(matches!(desk.engine.run().state().phase(), Phase::Ended(_)));
}

#[test]
fn a_stop_that_keeps_the_position_plans_no_closing_order() {
    let mut desk = Desk::running(false);
    desk.fill(11);
    let commands = desk.engine.on_stop(T0 + 3_000, true);
    assert_eq!(
        exits(&commands),
        vec![Exit {
            reason: Reason::Command,
            position: PositionAtEnd::Kept,
        }]
    );
    desk.engine.begin_cancel();
    assert_eq!(desk.engine.closing_order(dec!(-0.11)), None);
    assert!(!desk.engine.position_must_be_zero());
}

#[test]
fn a_lost_stream_keeps_its_first_time_until_it_returns() {
    let mut desk = Desk::running(false);
    desk.engine.observe_stream(Some(T0 + 1_000));
    desk.engine.observe_stream(Some(T0 + 4_000));
    assert_eq!(desk.engine.stream_lost_since_ms(), Some(T0 + 1_000));
    desk.engine.on_prices(T0 + 9_900, Prices::flat(dec!(64.00)));
    assert!(desk.engine.on_tick(T0 + 10_000).is_empty());
    desk.engine
        .on_prices(T0 + 11_000, Prices::flat(dec!(64.00)));
    let commands = desk.engine.on_tick(T0 + 11_001);
    assert_eq!(exits(&commands).len(), 1);
    assert_eq!(exits(&commands)[0].reason, Reason::Failure);
    let mut other = Desk::running(false);
    other.engine.observe_stream(Some(T0 + 1_000));
    other.engine.observe_stream(None);
    assert_eq!(other.engine.stream_lost_since_ms(), None);
}

#[test]
fn the_status_reports_a_quiet_run_without_attention() {
    let mut desk = Desk::running(false);
    desk.engine.on_prices(T0 + 1_000, Prices::flat(dec!(64.10)));
    let clocks = Clocks {
        now_ms: T0 + 1_500,
        dead_man_renewed_ms: T0 + 500,
        attention_margin: dec!(5),
        checkpoint: None,
        notes: Vec::new(),
    };
    let report = status::build(&desk.engine, &clocks);
    assert_eq!(report.state, "run");
    assert_eq!(report.reason, None);
    assert_eq!(report.h, 10);
    assert_eq!(report.pos, "0");
    assert_eq!((report.orders_resting, report.orders_expected), (20, 20));
    assert_eq!(
        (report.v0.as_str(), report.floor.as_str(), report.v.as_str()),
        ("100", "80", "100")
    );
    assert_eq!(report.age_data_ms, 500);
    assert_eq!(report.age_deadman_ms, 1_000);
    assert!(report.attention.is_empty());
    let body = status::render(&report);
    assert!(body.contains("\"state\":\"run\""));
    assert!(status::response(&body).starts_with("HTTP/1.1 200 OK\r\n"));
}

#[test]
fn the_status_asks_for_attention_after_a_failure_exit() {
    let mut desk = Desk::running(true);
    desk.fill(9);
    let unprotected = Clocks {
        now_ms: T0 + 1_500,
        dead_man_renewed_ms: T0 + 500,
        attention_margin: dec!(5),
        checkpoint: None,
        notes: Vec::new(),
    };
    let report = status::build(&desk.engine, &unprotected);
    assert_eq!(report.state, "attention");
    assert_eq!(
        report.attention,
        vec!["a position is open without its backstop order".to_string()]
    );
    let client_id = desk.by_level[&14].clone();
    desk.engine.on_order(OrderFact {
        time_ms: T0 + 2_000,
        client_id,
        fact: Fact::Gone,
    });
    let report = status::build(&desk.engine, &unprotected);
    assert_eq!(report.phase, "closing");
    assert_eq!(report.reason.as_deref(), Some("failure"));
    assert!(
        report
            .attention
            .contains(&"the run ended by failure".to_string())
    );
}

#[test]
fn client_ids_are_short_distinct_and_recognised() {
    assert_eq!(base36(0), "0");
    assert_eq!(base36(35), "z");
    assert_eq!(base36(36), "10");
    let mut ids = ClientIds::new(T0);
    let first = ids.grid(20);
    let second = ids.grid(20);
    let closing = ids.closing();
    let backstop = ids.backstop();
    assert_ne!(first, second);
    for id in [&first, &second, &closing, &backstop] {
        assert!(ids.owns(id));
        assert!(id.len() <= 36);
        assert!(
            id.chars()
                .all(|letter| letter.is_ascii_alphanumeric() || letter == '-')
        );
    }
    assert!(!ids.owns("by-hand-1"));
    assert!(!ClientIds::new(T0 + 1).owns(&first));
}

#[test]
fn a_journal_line_is_one_json_object() {
    let line = Journal::line(T0, "fill", json!({ "price": "62.72" }));
    let parsed: serde_json::Value = serde_json::from_str(&line).expect("json");
    assert_eq!(parsed["time_ms"], json!(T0));
    assert_eq!(parsed["kind"], json!("fill"));
    assert_eq!(parsed["detail"]["price"], json!("62.72"));
    assert!(!line.contains('\n'));
}

#[test]
fn replacement_orders_are_sent_nearest_level_first() {
    let mut desk = Desk::running(false);
    let mut commands = Vec::new();
    for level in [9, 8, 7] {
        let client_id = desk.by_level[&level].clone();
        let time_ms = desk.tick();
        desk.trades += 1;
        commands.extend(desk.engine.on_order(OrderFact {
            time_ms,
            client_id,
            fact: Fact::Trade {
                trade_id: Some(desk.trades),
                quantity: dec!(0.11),
                price: dec!(51.20) + dec!(1.28) * Decimal::from(level),
                fee: Decimal::ZERO,
                maker: true,
            },
        }));
    }
    let empty_level = desk.engine.run().state().empty_level();
    assert_eq!(empty_level, 7);
    let sent: Vec<u32> = places(&commands).iter().map(|order| order.level).collect();
    assert_eq!(sent, vec![10, 9, 8]);
    commands.insert(
        1,
        Command::CancelBackstop {
            client_id: "kept-first".to_string(),
        },
    );
    let ordered = places_nearest_first(commands, empty_level);
    assert!(matches!(
        ordered.first(),
        Some(Command::CancelBackstop { .. })
    ));
    let sent: Vec<u32> = places(&ordered).iter().map(|order| order.level).collect();
    assert_eq!(sent, vec![8, 9, 10]);
}
