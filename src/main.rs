#![forbid(unsafe_code)]
//! SigmaOS-service-health — service health CLI.
//!
//! Commands:
//!   status              overall system state + failed count
//!   failed              list failed units
//!   health <unit>       per-unit health detail
//!   class <unit>        health class only
//!   units <pattern>     health of all units matching pattern
//!   summary [pattern]   class histogram
//!
//! Env: SIGMAOS_SYSTEMCTL.

use std::process::ExitCode;

use service_health::{
    failed_units, health_of_units, summarize, system_state, unit_health, HealthClass,
};

fn fail(msg: impl std::fmt::Display) -> ExitCode {
    eprintln!("sigmaos-service-health: {msg}");
    ExitCode::from(1)
}

fn usage() -> ExitCode {
    eprintln!("usage: sigmaos-service-health <status|failed|health|class|units|summary> ...");
    ExitCode::from(2)
}

fn class_name(c: HealthClass) -> &'static str {
    match c {
        HealthClass::Ok => "ok",
        HealthClass::Degraded => "degraded",
        HealthClass::Failed => "failed",
        HealthClass::Starting => "starting",
        HealthClass::Inactive => "inactive",
        HealthClass::Unknown => "unknown",
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = args.first() else {
        return usage();
    };
    match cmd.as_str() {
        "status" => {
            let st = match system_state() {
                Ok(s) => s,
                Err(e) => return fail(e),
            };
            let failed = failed_units().unwrap_or_default();
            println!("system: {:?}", st);
            println!("failed units: {}", failed.len());
            if !st.is_ok() {
                ExitCode::from(1)
            } else {
                ExitCode::SUCCESS
            }
        }
        "failed" => match failed_units() {
            Ok(v) => {
                if v.is_empty() {
                    println!("no failed units");
                }
                for f in v {
                    println!(
                        "{}\t{} {} {}\t{}",
                        f.unit, f.active, f.sub, f.load, f.description
                    );
                }
                ExitCode::SUCCESS
            }
            Err(e) => fail(e),
        },
        "health" => {
            let Some(u) = args.get(1) else { return usage() };
            match unit_health(u) {
                Ok(h) => {
                    println!("unit: {}", h.unit);
                    println!("  class: {}", class_name(h.class()));
                    println!("  active: {} ({})", h.active_state, h.sub_state);
                    println!(
                        "  result: {} restarts: {} exit: {}",
                        h.result, h.n_restarts, h.exec_main_status
                    );
                    println!("  file-state: {}", h.unit_file_state);
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            }
        }
        "class" => {
            let Some(u) = args.get(1) else { return usage() };
            match unit_health(u) {
                Ok(h) => {
                    println!("{}", class_name(h.class()));
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            }
        }
        "units" | "summary" => {
            let pat = args.get(1).map(String::as_str).unwrap_or("");
            // enumerate candidate units via systemctl list-units
            let out = std::process::Command::new(
                std::env::var("SIGMAOS_SYSTEMCTL").unwrap_or_else(|_| "systemctl".into()),
            )
            .args([
                "list-units",
                "--all",
                "--no-legend",
                "--no-pager",
                "--plain",
            ])
            .output();
            let Ok(o) = out else {
                return fail("systemctl failed");
            };
            let mut units = Vec::new();
            for line in String::from_utf8_lossy(&o.stdout).lines() {
                let t = line.trim().trim_start_matches('●').trim_start();
                let name = t.split_whitespace().next().unwrap_or("");
                if !name.is_empty() && (pat.is_empty() || name.contains(pat)) {
                    units.push(name.to_string());
                }
            }
            let health = health_of_units(&units);
            if cmd == "units" {
                for h in &health {
                    println!(
                        "{:<45} {:<10} {:<10} {}",
                        h.unit,
                        class_name(h.class()),
                        h.active_state,
                        h.sub_state
                    );
                }
            } else {
                let sums = summarize(&health);
                for (c, n) in sums {
                    println!("{:<10} {}", class_name(c), n);
                }
            }
            ExitCode::SUCCESS
        }
        _ => usage(),
    }
}
