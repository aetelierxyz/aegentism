use std::path::Path;

use aegent_mm_core::program::Checkpoint;
use aegent_mm_core::state::{Phase, Reason};
use aegent_mm_core::stop::risk_ratio;
use aegent_mm_core::value::profit_last;
use rust_decimal::Decimal;
use serde::Serialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::watch;

use crate::engine::Engine;

pub const STATUS_FILE: &str = "status.json";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CheckpointView {
    pub time_ms: u64,
    pub v: String,
    pub at_or_above_start: bool,
}

impl CheckpointView {
    pub fn of(checkpoint: &Checkpoint) -> CheckpointView {
        CheckpointView {
            time_ms: checkpoint.time_ms,
            v: checkpoint.wallet_value.normalize().to_string(),
            at_or_above_start: checkpoint.at_or_above_start,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Status {
    pub time_ms: u64,
    pub state: String,
    pub phase: String,
    pub reason: Option<String>,
    pub h: u32,
    pub pos: String,
    pub pi_last: String,
    pub v: String,
    pub v0: String,
    pub floor: String,
    pub rho: Option<String>,
    pub orders_resting: usize,
    pub orders_expected: usize,
    pub backstop: Option<String>,
    pub age_data_ms: u64,
    pub age_stream_ms: u64,
    pub age_deadman_ms: u64,
    pub checkpoint: Option<CheckpointView>,
    pub attention: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Clocks {
    pub now_ms: u64,
    pub dead_man_renewed_ms: u64,
    pub attention_margin: Decimal,
    pub checkpoint: Option<Checkpoint>,
    pub notes: Vec<String>,
}

pub fn reason_name(reason: Reason) -> &'static str {
    match reason {
        Reason::Guard => "guard",
        Reason::Backstop => "backstop",
        Reason::Failure => "failure",
        Reason::Risk => "risk",
        Reason::StopLoss => "sl",
        Reason::Price => "price",
        Reason::TakeProfit => "tp",
        Reason::Command => "command",
    }
}

pub fn phase_name(phase: Phase) -> &'static str {
    match phase {
        Phase::Init => "init",
        Phase::Run => "run",
        Phase::Closing(_) => "closing",
        Phase::Ended(_) => "ended",
    }
}

fn text(value: Decimal) -> String {
    value.normalize().to_string()
}

pub fn build(engine: &Engine, clocks: &Clocks) -> Status {
    let run = engine.run();
    let phase = run.state().phase();
    let live = run.state().is_live();
    let exit = run.state().exit();
    let value = engine.wallet_value();
    let floor = run.program().floor();
    let orders_resting = engine
        .resting()
        .len()
        .saturating_sub(engine.unacknowledged());
    let orders_expected = if live { run.quote().len() } else { 0 };
    let mut attention = clocks.notes.clone();
    if value - floor <= clocks.attention_margin {
        attention.push("the wallet value is near the floor".to_string());
    }
    if phase == Phase::Run && orders_resting != orders_expected {
        attention.push("the resting orders differ from the quote".to_string());
    }
    if let Some(exit) = exit
        && matches!(
            exit.reason,
            Reason::Guard | Reason::Backstop | Reason::Failure | Reason::Risk
        )
    {
        attention.push(format!("the run ended by {}", reason_name(exit.reason)));
    }
    if engine.position_unprotected() {
        attention.push("a position is open without its backstop order".to_string());
    }
    if live && !run.books_agree() {
        attention.push("the ledger and the levels disagree on the position".to_string());
    }
    let state = if attention.is_empty() {
        phase_name(phase)
    } else {
        "attention"
    };
    Status {
        time_ms: clocks.now_ms,
        state: state.to_string(),
        phase: phase_name(phase).to_string(),
        reason: exit.map(|exit| reason_name(exit.reason).to_string()),
        h: run.state().empty_level(),
        pos: text(run.position()),
        pi_last: text(profit_last(run.instance(), run.state(), run.prices())),
        v: text(value),
        v0: text(run.program().start_value()),
        floor: text(floor),
        rho: risk_ratio(run.instance(), run.state(), run.prices().mark)
            .map(|ratio| text(ratio.round_dp(4))),
        orders_resting,
        orders_expected,
        backstop: engine.backstop().trigger().map(text),
        age_data_ms: clocks.now_ms.saturating_sub(run.last_price_ms()),
        age_stream_ms: engine
            .stream_lost_since_ms()
            .map_or(0, |since| clocks.now_ms.saturating_sub(since)),
        age_deadman_ms: clocks.now_ms.saturating_sub(clocks.dead_man_renewed_ms),
        checkpoint: clocks.checkpoint.as_ref().map(CheckpointView::of),
        attention,
    }
}

pub fn render(status: &Status) -> String {
    serde_json::to_string(status).unwrap_or_else(|_| "{}".to_string())
}

pub fn write_file(directory: &Path, body: &str) -> std::io::Result<()> {
    let target = directory.join(STATUS_FILE);
    let staging = directory.join(format!("{STATUS_FILE}.part"));
    std::fs::write(&staging, body)?;
    std::fs::rename(staging, target)
}

pub fn response(body: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
        body.len(),
        body
    )
}

pub async fn serve(listen: String, latest: watch::Receiver<String>) -> std::io::Result<()> {
    let listener = TcpListener::bind(&listen).await?;
    loop {
        let (mut socket, _) = listener.accept().await?;
        let body = latest.borrow().clone();
        tokio::spawn(async move {
            let mut request = [0u8; 1024];
            let _ = socket.read(&mut request).await;
            let _ = socket.write_all(response(&body).as_bytes()).await;
            let _ = socket.shutdown().await;
        });
    }
}
