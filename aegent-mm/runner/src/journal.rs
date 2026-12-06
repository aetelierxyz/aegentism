use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

pub const EVENTS_FILE: &str = "events.jsonl";
pub const GUARD_FILE: &str = "guard-tripped.json";
pub const CHECK_FILE: &str = "check.json";

pub fn write_check(directory: &Path, report: &Value) -> std::io::Result<()> {
    std::fs::create_dir_all(directory)?;
    let body = serde_json::to_string_pretty(report).unwrap_or_else(|_| report.to_string());
    std::fs::write(directory.join(CHECK_FILE), body)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Journal {
    directory: PathBuf,
}

impl Journal {
    pub fn open(directory: &Path) -> std::io::Result<Journal> {
        std::fs::create_dir_all(directory)?;
        Ok(Journal {
            directory: directory.to_path_buf(),
        })
    }

    pub fn directory(&self) -> &Path {
        &self.directory
    }

    pub fn line(time_ms: u64, kind: &str, detail: Value) -> String {
        json!({ "time_ms": time_ms, "kind": kind, "detail": detail }).to_string()
    }

    pub fn write(&self, time_ms: u64, kind: &str, detail: Value) {
        let line = Journal::line(time_ms, kind, detail);
        let opened = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.directory.join(EVENTS_FILE));
        if let Ok(mut file) = opened {
            let _ = writeln!(file, "{line}");
        }
    }

    pub fn record_path(&self, run_tag: &str) -> PathBuf {
        self.directory.join(format!("run-{run_tag}.json"))
    }

    pub fn write_record(&self, run_tag: &str, record: &Value) -> std::io::Result<()> {
        std::fs::write(self.record_path(run_tag), record.to_string())
    }

    pub fn guard_path(&self) -> PathBuf {
        self.directory.join(GUARD_FILE)
    }

    pub fn guard_tripped(&self) -> bool {
        self.guard_path().exists()
    }

    pub fn trip_guard(&self, time_ms: u64, wallet_value: &str, floor: &str) -> std::io::Result<()> {
        std::fs::write(
            self.guard_path(),
            json!({ "time_ms": time_ms, "v": wallet_value, "floor": floor }).to_string(),
        )
    }
}
