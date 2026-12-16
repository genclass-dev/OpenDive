// `opendive bench` and `opendive demo`: run the fake-desktop scenarios. Nothing real is touched,
// so this needs no permissions and is safe to run anywhere.

use std::sync::Arc;

use opendive_bench::{bench_config, run_floor, run_observed, run_remembering, scenarios, Report};
use opendive_core::engine::{EngineConfig, Status, Vision};
use opendive_core::habit::{HabitStore, MemoryHabits};
use opendive_core::model::ModelProvider;
use opendive_model::ProviderConfig;
use opendive_runtime::{build_model, Config};
use serde::Serialize;

use crate::term::{ms, with_flags, Ui};

pub struct BenchArgs {
    pub floor: bool,
    pub runs: u32,
    pub scenario: Option<String>,
}

#[derive(Serialize)]
struct BenchOutput {
    version: &'static str,
    model: String,
    floor: Vec<Report>,
    runs: Vec<Report>,
    summary: Option<Summary>,
}

#[derive(Serialize)]
struct Summary {
    passed: usize,
    total: usize,
    /// Median over runs, milliseconds.
    first_action_ms: f32,
    /// Median wall time per action over passing runs.
    ms_per_action: f32,
    /// The same for the scripted floor: the loop without any model latency.
    floor_ms_per_action: f32,
}

fn median(mut v: Vec<f32>) -> f32 {
    if v.is_empty() {
        return 0.0;
    }
    v.sort_by(|a, b| a.total_cmp(b));
    v[v.len() / 2]
}

fn engine_cfg(cfg: &Config) -> EngineConfig {
    // The user's speed and pointer settings, but nothing real is sent, so no review pauses, and
    // the fake screen has no pixels, so no screenshots.
    EngineConfig {
        review: false,
        vision: Vision::Off,
        ..cfg.engine()
    }
}

fn row(ui: &Ui, r: &Report) {
    let mark = if r.passed { ui.ok() } else { ui.bad() };
    println!(
        "  {} {:<9} {:<28} {:>2} turn{} {:>2} actions  total {:>8}  first action {:>8}  per action {:>8}{}",
        mark,
        r.scenario,
        truncate(&r.model, 28),
        r.turns,
        if r.turns == 1 { " " } else { "s" },
        r.actions,
        ms(r.total_ms as f32),
        ms(r.first_action_ms),
        ms(r.ms_per_action()),
        if r.passed { String::new() } else { format!("  {}", ui.red(&r.why)) }
    );
}

fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        let mut t: String = s.chars().take(n - 1).collect();
        t.push('…');
        t
    }
}

pub async fn bench(cfg: Config, args: BenchArgs, ui: Ui) -> i32 {
    let all = scenarios();
    let chosen: Vec<_> = all
        .iter()
        .filter(|s| args.scenario.as_deref().is_none_or(|n| n == s.name))
        .collect();
    if chosen.is_empty() {
        eprintln!(
            "opendive: no such scenario. Available: {}",
            all.iter().map(|s| s.name).collect::<Vec<_>>().join(", ")
        );
        return 2;
    }

    // A model was asked for and cannot be built (no key, say): the floor still runs, but the
    // command ends with exit code 2, so that a script does not take it for a pass.
    let mut model_missing = false;
    let model: Option<Arc<dyn ModelProvider>> = if args.floor {
        None
    } else {
        match build_model(&cfg) {
            Ok(m) => Some(m),
            Err(e) => {
                eprintln!("{} {e}", ui.bad());
                eprintln!(
                    "{}",
                    ui.dim("Running the scripted floor only (use --floor to ask for that).")
                );
                model_missing = true;
                None
            }
        }
    };

    let mut out = BenchOutput {
        version: env!("CARGO_PKG_VERSION"),
        model: model.as_ref().map(|m| m.id()).unwrap_or_default(),
        floor: Vec::new(),
        runs: Vec::new(),
        summary: None,
    };
    if !ui.json {
        println!(
            "{}",
            ui.bold("Floor: the loop itself, with the ideal reply and no model latency")
        );
    }
    for s in &chosen {
        let r = run_floor(s).await;
        if !ui.json {
            row(&ui, &r);
        }
        out.floor.push(r);
    }

    if let Some(model) = model {
        if !ui.json {
            println!(
                "{}",
                ui.bold(&format!(
                    "{}: {} run{} per scenario",
                    model.id(),
                    args.runs,
                    if args.runs == 1 { "" } else { "s" }
                ))
            );
        }
        model.warm().await;
        let ecfg = engine_cfg(&cfg);
        for s in &chosen {
            for _ in 0..args.runs.max(1) {
                let r = run_observed(s, model.clone(), ecfg.clone(), |_| {}).await;
                if !ui.json {
                    row(&ui, &r);
                }
                out.runs.push(r);
            }
        }
        let passing: Vec<&Report> = out.runs.iter().filter(|r| r.passed).collect();
        let summary = Summary {
            passed: passing.len(),
            total: out.runs.len(),
            first_action_ms: median(
                out.runs
                    .iter()
                    .filter(|r| r.first_action_ms > 0.0)
                    .map(|r| r.first_action_ms)
                    .collect(),
            ),
            ms_per_action: median(passing.iter().map(|r| r.ms_per_action()).collect()),
            floor_ms_per_action: median(out.floor.iter().map(|r| r.ms_per_action()).collect()),
        };
        if !ui.json {
            println!(
                "{} {}/{} passed · median first action {} · median per action {} (floor {})",
                if summary.passed == summary.total {
                    ui.ok()
                } else {
                    ui.bad()
                },
                summary.passed,
                summary.total,
                ms(summary.first_action_ms),
                ms(summary.ms_per_action),
                ms(summary.floor_ms_per_action)
            );
        }
        out.summary = Some(summary);
    }
    if ui.json {
        println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
    }
    if model_missing {
        eprintln!(
            "{} The model was not run, so this is not a pass. Fix the problem above, or pass --floor to time the floor alone.",
            ui.bad()
        );
        return 2;
    }
    let floor_ok = out.floor.iter().all(|r| r.passed);
    let runs_ok = out.runs.iter().all(|r| r.passed);
    if floor_ok && runs_ok {
        0
    } else {
        1
    }
}

/// Why a practice run did not pass, in words that say what to do next. The end state is only
/// blamed when the model finished; when the run failed, the failure itself is given, with the
/// address (port included) when nothing answered there.
fn why_not(status: Status, why: &str, provider: &ProviderConfig) -> String {
    // `why` is "Status: summary" for a run that did not finish.
    let detail = why.split_once(": ").map_or(why, |(_, d)| d);
    let detail = with_flags(detail);
    match status {
        Status::Done => format!("The end state is wrong: {why}"),
        Status::Failed => {
            let unreachable =
                detail.contains("could not reach") || detail.contains("did not answer in time");
            if unreachable {
                let info = provider.service.info();
                format!(
                    "The model could not be reached at {} ({}). {}\n  {}",
                    provider.effective_base_url(),
                    info.name,
                    if info.local {
                        "Start that server, or choose another service with --provider NAME."
                    } else {
                        "Check the address and the network."
                    },
                    detail
                )
            } else {
                format!("The run failed: {detail}")
            }
        }
        Status::OutOfTurns => format!("The model ran out of turns: {detail}"),
        Status::Stopped => format!("The run was stopped: {detail}"),
    }
}

/// One scenario on the fake desktop with the configured model, printed live.
pub async fn demo(cfg: Config, scenario: Option<String>, again: bool, ui: Ui) -> i32 {
    let all = scenarios();
    let name = scenario.unwrap_or_else(|| "note".into());
    let Some(s) = all.iter().find(|s| s.name == name) else {
        eprintln!(
            "opendive: no such scenario. Available: {}",
            all.iter().map(|s| s.name).collect::<Vec<_>>().join(", ")
        );
        return 2;
    };
    let model = match build_model(&cfg) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("{} {e}", ui.bad());
            return 2;
        }
    };
    if !ui.json {
        println!(
            "{} {} · {} · practice desktop (nothing on your computer is touched)",
            ui.bold("OpenDive"),
            env!("CARGO_PKG_VERSION"),
            model.id()
        );
        println!("{} {}", ui.accent("›"), s.task);
    }
    model.warm().await;
    let mut reviewing = false;
    // With --again, what the first run teaches is kept for the second, and nowhere else.
    let habits: Option<Arc<dyn HabitStore>> =
        again.then(|| Arc::new(MemoryHabits::new()) as Arc<dyn HabitStore>);
    let r = run_remembering(s, model.clone(), engine_cfg(&cfg), habits.clone(), |ev| {
        reviewing = ui.event(ev, reviewing)
    })
    .await;
    if again && r.passed {
        if !ui.json {
            println!(
                "{} The task was done correctly in {} · {} turn{} · {} actions · first action after {}",
                ui.ok(),
                ms(r.total_ms as f32),
                r.turns,
                if r.turns == 1 { "" } else { "s" },
                r.actions,
                ms(r.first_action_ms)
            );
            println!(
                "{} {} {}",
                ui.accent("›"),
                s.task,
                ui.dim("(again, on a fresh practice desktop)")
            );
        }
        let mut reviewing = false;
        let second = run_remembering(s, model, engine_cfg(&cfg), habits, |ev| {
            reviewing = ui.event(ev, reviewing)
        })
        .await;
        if ui.json {
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({ "first": r, "again": second }))
                    .unwrap_or_default()
            );
        } else if second.passed {
            println!(
                "{} Done correctly again in {} · {} model turn{} · {} actions · first action after {}",
                ui.ok(),
                ms(second.total_ms as f32),
                second.turns,
                if second.turns == 1 { "" } else { "s" },
                second.actions,
                ms(second.first_action_ms)
            );
        } else {
            println!(
                "{} {}",
                ui.bad(),
                why_not(second.status, &second.why, &cfg.provider)
            );
        }
        return if second.passed { 0 } else { 1 };
    }
    if ui.json {
        println!("{}", serde_json::to_string_pretty(&r).unwrap_or_default());
    } else if r.passed {
        println!(
            "{} The task was done correctly in {} · {} turn{} · {} actions · first action after {}",
            ui.ok(),
            ms(r.total_ms as f32),
            r.turns,
            if r.turns == 1 { "" } else { "s" },
            r.actions,
            ms(r.first_action_ms)
        );
    } else {
        println!("{} {}", ui.bad(), why_not(r.status, &r.why, &cfg.provider));
    }
    let _ = bench_config;
    if r.passed {
        0
    } else {
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opendive_model::Service;

    #[test]
    fn a_model_that_cannot_be_reached_is_said_so_with_the_port_and_the_flag() {
        let why = "Failed: model error: ollama: no model is configured and the server could not be asked for one (could not reach ollama at 127.0.0.1: error sending request: Connection refused (os error 61) (is the local server running?)). Set OPENDIVE_MODEL.";
        let text = why_not(
            Status::Failed,
            why,
            &ProviderConfig::preset(Service::Ollama),
        );
        assert!(
            text.starts_with(
                "The model could not be reached at http://127.0.0.1:11434/v1 (ollama). Start that server"
            ),
            "{text}"
        );
        assert!(
            text.contains("Pass --model NAME (or set OPENDIVE_MODEL)."),
            "{text}"
        );
        assert!(!text.contains("end state"), "{text}");
        assert!(!text.contains("Failed:"), "{text}");

        let text = why_not(
            Status::Failed,
            "Failed: timed out: openai at api.openai.com did not answer in time",
            &ProviderConfig::preset(Service::OpenAi),
        );
        assert!(
            text.starts_with(
                "The model could not be reached at https://api.openai.com/v1 (openai). Check the address"
            ),
            "{text}"
        );
    }

    #[test]
    fn the_end_state_is_only_blamed_when_the_model_finished() {
        let provider = ProviderConfig::preset(Service::Mock);
        assert_eq!(
            why_not(Status::Done, "title is \"\"", &provider),
            "The end state is wrong: title is \"\""
        );
        assert_eq!(
            why_not(
                Status::Failed,
                "Failed: model error: openai: HTTP 401",
                &provider
            ),
            "The run failed: model error: openai: HTTP 401"
        );
        assert_eq!(
            why_not(Status::OutOfTurns, "OutOfTurns: 60 turns", &provider),
            "The model ran out of turns: 60 turns"
        );
        assert_eq!(
            why_not(Status::Stopped, "Stopped: stopped", &provider),
            "The run was stopped: stopped"
        );
    }
}
