#![forbid(unsafe_code)]
// SPDX-License-Identifier: GPL-3.0-or-later
//! SigmaOS-service-health: systemd service health monitoring.
//!
//! - `systemctl is-system-running` → overall state
//!   (running/degraded/starting/maintenance/offline/initializing).
//! - `systemctl --failed` → failed unit list.
//! - `systemctl show <unit> -p …` → per-unit health: ActiveState,
//!   SubState, Result, NRestarts, ExecMainStatus, ActiveEnterTimestamp.
//! - Health scoring: classify units as ok/degraded/failed/starting.
//!
//! Env: `SIGMAOS_SYSTEMCTL`.

use std::collections::BTreeMap;
use std::io;
use std::process::Command;

fn systemctl_bin() -> String {
    std::env::var("SIGMAOS_SYSTEMCTL").unwrap_or_else(|_| "systemctl".into())
}

fn run(args: &[&str]) -> io::Result<std::process::Output> {
    Command::new(systemctl_bin()).args(args).output()
}

/// Overall system state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SystemState {
    /// Everything's fine.
    Running,
    /// Some unit failed but system usable.
    Degraded,
    /// Still booting.
    Starting,
    /// Emergency/maintenance mode.
    Maintenance,
    /// systemd not running as PID1.
    Offline,
    /// Early boot.
    Initializing,
    /// Unknown/other.
    Unknown,
}

impl SystemState {
    /// Parse `is-system-running` output (may exit nonzero for
    /// degraded/starting — output is authoritative).
    pub fn parse(s: &str) -> Self {
        match s.trim() {
            "running" => Self::Running,
            "degraded" => Self::Degraded,
            "starting" => Self::Starting,
            "maintenance" => Self::Maintenance,
            "offline" => Self::Offline,
            "initializing" => Self::Initializing,
            _ => Self::Unknown,
        }
    }
    /// Whether this state is "healthy enough".
    pub fn is_ok(self) -> bool {
        matches!(self, Self::Running | Self::Degraded)
    }
}

/// Query overall state.
pub fn system_state() -> io::Result<SystemState> {
    // is-system-running exits 0 only for "running"; others nonzero —
    // still read stdout.
    let out = run(&["is-system-running", "--no-pager"])?;
    Ok(SystemState::parse(&String::from_utf8_lossy(&out.stdout)))
}

/// A failed unit row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailedUnit {
    /// Unit name.
    pub unit: String,
    /// LOAD state.
    pub load: String,
    /// ACTIVE state.
    pub active: String,
    /// SUB state.
    pub sub: String,
    /// Description.
    pub description: String,
}

/// `systemctl --failed` parse (with ● marker handling).
pub fn failed_units() -> io::Result<Vec<FailedUnit>> {
    let out = run(&["--failed", "--no-pager", "--no-legend"])?;
    if !out.status.success() && out.stdout.is_empty() {
        return Ok(Vec::new());
    }
    Ok(parse_unit_table(&String::from_utf8_lossy(&out.stdout)))
}

/// Parse `list-units`-style table: UNIT LOAD ACTIVE SUB DESC…
pub fn parse_unit_table(out: &str) -> Vec<FailedUnit> {
    let mut v = Vec::new();
    for line in out.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with("UNIT") {
            continue;
        }
        // strip leading ● marker
        let t = t.trim_start_matches('●').trim_start();
        let parts: Vec<&str> = t.split_whitespace().collect();
        if parts.len() < 4 {
            continue;
        }
        v.push(FailedUnit {
            unit: parts[0].to_string(),
            load: parts[1].to_string(),
            active: parts[2].to_string(),
            sub: parts[3].to_string(),
            description: parts[4..].join(" "),
        });
    }
    v
}

/// Per-unit health snapshot.
#[derive(Debug, Clone, Default)]
pub struct UnitHealth {
    /// Unit name.
    pub unit: String,
    /// ActiveState (active/inactive/failed/activating…).
    pub active_state: String,
    /// SubState (running/exited/dead/auto-restart…).
    pub sub_state: String,
    /// Result (success/exit-code/signal/timeout…).
    pub result: String,
    /// Restart counter.
    pub n_restarts: u32,
    /// ExecMainStatus (exit code).
    pub exec_main_status: i32,
    /// Unit file state.
    pub unit_file_state: String,
    /// ActiveEnterTimestampMonotonic (µs).
    pub active_enter_mono: u64,
}

impl UnitHealth {
    /// Classify health.
    pub fn class(&self) -> HealthClass {
        if self.active_state == "failed"
            || self.result != "success"
                && !self.result.is_empty()
                && self.active_state == "inactive"
        {
            return HealthClass::Failed;
        }
        match self.active_state.as_str() {
            "active" => match self.sub_state.as_str() {
                "running" | "exited" | "listening" => HealthClass::Ok,
                "auto-restart" | "activating" => HealthClass::Starting,
                _ => HealthClass::Degraded,
            },
            "activating" | "reloading" => HealthClass::Starting,
            "inactive" | "dead" => HealthClass::Inactive,
            "failed" => HealthClass::Failed,
            _ => HealthClass::Unknown,
        }
    }
}

/// Health classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum HealthClass {
    /// Running fine.
    Ok,
    /// Active but unusual substate.
    Degraded,
    /// Failed.
    Failed,
    /// Starting/activating.
    Starting,
    /// Inactive (may be normal for oneshot/socket-activated).
    Inactive,
    /// Couldn't determine.
    Unknown,
}

/// `systemctl show <unit> -p …` → UnitHealth.
pub fn unit_health(unit: &str) -> io::Result<UnitHealth> {
    let out = run(&[
        "show",
        unit,
        "-p",
        "ActiveState,SubState,Result,NRestarts,ExecMainStatus,UnitFileState,ActiveEnterTimestampMonotonic",
        "--no-pager",
    ])?;
    if !out.status.success() {
        return Err(io::Error::other(format!("systemctl show {unit} failed")));
    }
    let mut h = UnitHealth {
        unit: unit.to_string(),
        ..Default::default()
    };
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let Some(eq) = line.find('=') else { continue };
        let k = &line[..eq];
        let v = &line[eq + 1..];
        match k {
            "ActiveState" => h.active_state = v.to_string(),
            "SubState" => h.sub_state = v.to_string(),
            "Result" => h.result = v.to_string(),
            "NRestarts" => h.n_restarts = v.parse().unwrap_or(0),
            "ExecMainStatus" => h.exec_main_status = v.parse().unwrap_or(-1),
            "UnitFileState" => h.unit_file_state = v.to_string(),
            "ActiveEnterTimestampMonotonic" => h.active_enter_mono = v.parse().unwrap_or(0),
            _ => {}
        }
    }
    Ok(h)
}

/// Health of all units matching a pattern — via list-units then
/// per-unit show. Expensive for all units; use sparingly.
pub fn health_of_units(units: &[String]) -> Vec<UnitHealth> {
    units.iter().filter_map(|u| unit_health(u).ok()).collect()
}

/// Summary counts by class.
pub fn summarize(health: &[UnitHealth]) -> BTreeMap<HealthClass, usize> {
    let mut m = BTreeMap::new();
    for h in health {
        *m.entry(h.class()).or_insert(0) += 1;
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_parse() {
        assert_eq!(SystemState::parse("running"), SystemState::Running);
        assert_eq!(SystemState::parse("degraded\n"), SystemState::Degraded);
        assert_eq!(SystemState::parse("weird"), SystemState::Unknown);
        assert!(SystemState::Running.is_ok());
        assert!(SystemState::Degraded.is_ok());
        assert!(!SystemState::Maintenance.is_ok());
    }

    #[test]
    fn parse_failed_table() {
        let out = "UNIT LOAD ACTIVE SUB DESCRIPTION\n\
                   ● casper-md5check.service loaded failed failed casper-md5check Verify Live ISO checksums\n";
        let v = parse_unit_table(out);
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].unit, "casper-md5check.service");
        assert_eq!(v[0].active, "failed");
    }

    #[test]
    fn health_class() {
        let mut h = UnitHealth {
            active_state: "active".into(),
            sub_state: "running".into(),
            result: "success".into(),
            ..Default::default()
        };
        assert_eq!(h.class(), HealthClass::Ok);
        h.active_state = "failed".into();
        assert_eq!(h.class(), HealthClass::Failed);
        h.active_state = "activating".into();
        assert_eq!(h.class(), HealthClass::Starting);
        h.active_state = "inactive".into();
        h.sub_state = "dead".into();
        assert_eq!(h.class(), HealthClass::Inactive);
    }

    #[test]
    fn live_system() {
        if Command::new("systemctl").arg("--version").output().is_err() {
            return;
        }
        let st = system_state().unwrap();
        eprintln!("system state: {st:?}");
        let failed = failed_units().unwrap();
        eprintln!("{} failed units", failed.len());
        for f in &failed {
            let h = unit_health(&f.unit).unwrap();
            eprintln!(
                "{}: {:?} restarts={} result={}",
                f.unit,
                h.class(),
                h.n_restarts,
                h.result
            );
        }
        // a known-good unit
        if let Ok(h) = unit_health("dbus.service") {
            eprintln!("dbus: {:?} {}", h.class(), h.sub_state);
        }
    }
}
