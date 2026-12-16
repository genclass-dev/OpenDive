// Stream one prompt from the provider the environment configures and print the timings.
//
// Role: a hand-run check of a real service: time to open the connection, time to the first
// text, output speed, token counts. Nothing here runs in tests.
// Invariants: the API key is read from the environment and never printed.
//
// Usage:
//   cargo run -p opendive-model --example chat --release -- [options] [prompt words...]
//
// Options:
//   --provider NAME   preset name (openai, anthropic, openrouter, groq, cerebras, gemini, xai,
//                     mistral, deepseek, together, fireworks, azure, ollama, lmstudio,
//                     llamacpp, vllm, custom, mock); same as OPENDIVE_PROVIDER
//   --model ID        model id; same as OPENDIVE_MODEL
//   --speed S         fast (default), balanced or thorough
//   --max-tokens N    output limit (default 256)
//   --runs N          send the prompt N times on the same connection (default 1)
//   --no-warm         skip opening the connection ahead of the first request
//   --probe           only open the connection and print the protocol and the time; no prompt
//   --list            print the presets and their defaults, then exit
//
// Environment: OPENDIVE_PROVIDER, OPENDIVE_MODEL, OPENDIVE_BASE_URL, OPENDIVE_API_KEY,
// OPENDIVE_VISION, OPENDIVE_SPEED, or a service's own key variable (OPENAI_API_KEY,
// ANTHROPIC_API_KEY, OPENROUTER_API_KEY, GROQ_API_KEY, ...). With nothing set: a local Ollama.

use std::io::Write;

use opendive_core::clock::now_us;
use opendive_core::model::{Message, ModelRequest};
use opendive_model::{build, probe, ProviderConfig, Service, Speed, DEFAULTS_CHECKED, SERVICES};
use tokio_util::sync::CancellationToken;

struct Args {
    provider: Option<String>,
    model: Option<String>,
    speed: Option<Speed>,
    max_tokens: u32,
    runs: u32,
    warm: bool,
    probe: bool,
    list: bool,
    prompt: String,
}

fn parse_args() -> Result<Args, String> {
    let mut a = Args {
        provider: None,
        model: None,
        speed: None,
        max_tokens: 256,
        runs: 1,
        warm: true,
        probe: false,
        list: false,
        prompt: String::new(),
    };
    let mut words = Vec::new();
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        let mut value = |name: &str| it.next().ok_or_else(|| format!("{name} needs a value"));
        match arg.as_str() {
            "--provider" => a.provider = Some(value("--provider")?),
            "--model" => a.model = Some(value("--model")?),
            "--speed" => {
                a.speed = Some(match value("--speed")?.as_str() {
                    "fast" => Speed::Fast,
                    "balanced" => Speed::Balanced,
                    "thorough" => Speed::Thorough,
                    other => {
                        return Err(format!(
                            "unknown speed \"{other}\" (fast, balanced, thorough)"
                        ))
                    }
                })
            }
            "--max-tokens" => {
                a.max_tokens = value("--max-tokens")?
                    .parse()
                    .map_err(|_| "--max-tokens needs a number".to_string())?
            }
            "--runs" => {
                a.runs = value("--runs")?
                    .parse()
                    .map_err(|_| "--runs needs a number".to_string())?
            }
            "--no-warm" => a.warm = false,
            "--probe" => a.probe = true,
            "--list" => a.list = true,
            "-h" | "--help" => return Err(String::new()),
            other if other.starts_with("--") => return Err(format!("unknown option {other}")),
            _ => words.push(arg),
        }
    }
    a.prompt = if words.is_empty() {
        "Count from one to twenty in words, separated by commas.".to_string()
    } else {
        words.join(" ")
    };
    Ok(a)
}

fn ms(us: u64) -> String {
    format!("{:.1} ms", us as f64 / 1000.0)
}

fn list_presets() {
    println!("presets (model ids checked {DEFAULTS_CHECKED}):");
    for s in SERVICES {
        let model = if s.model.is_empty() {
            "(asked from the server, or set OPENDIVE_MODEL)"
        } else {
            s.model
        };
        let url = match (s.base_url.is_empty(), s.name) {
            (_, "mock") => "(no network)",
            (true, _) => "(set OPENDIVE_BASE_URL)",
            (false, _) => s.base_url,
        };
        println!("  {:<11} {:<52} {}", s.name, url, model);
        if !s.key_env.is_empty() {
            println!("  {:<11} key: {}", "", s.key_env.join(" or "));
        }
    }
}

#[tokio::main]
async fn main() {
    let args = match parse_args() {
        Ok(a) => a,
        Err(msg) => {
            if !msg.is_empty() {
                eprintln!("{msg}\n");
            }
            eprintln!("usage: chat [--provider NAME] [--model ID] [--speed fast|balanced|thorough] [--max-tokens N] [--runs N] [--no-warm] [--probe] [--list] [prompt...]");
            std::process::exit(2);
        }
    };
    if args.list {
        list_presets();
        return;
    }

    // The environment first; a --provider on the command line picks another preset but still
    // takes its key from the environment.
    let mut cfg = match &args.provider {
        Some(name) => {
            let Some(service) = Service::from_name(name) else {
                eprintln!("unknown provider \"{name}\"; try --list");
                std::process::exit(2);
            };
            let name = service.name().to_string();
            ProviderConfig::from_lookup(move |var| {
                if var == "OPENDIVE_PROVIDER" {
                    Some(name.clone())
                } else {
                    std::env::var(var).ok()
                }
            })
        }
        None => ProviderConfig::from_env(),
    };
    if let Some(m) = &args.model {
        cfg.model = m.clone();
    }
    if let Some(s) = args.speed {
        cfg.speed = s;
    }

    println!("service    {}", cfg.service.name());
    let base = cfg.effective_base_url();
    println!("base url   {}", if base.is_empty() { "none" } else { base });
    println!(
        "key        {}",
        if cfg.api_key.is_empty() {
            "none"
        } else {
            "set"
        }
    );

    if args.probe {
        for round in 1..=2 {
            match probe(&cfg).await {
                Ok(p) => println!(
                    "probe {round}    {} in {} (status {}){}",
                    p.http_version,
                    ms(p.micros),
                    p.status,
                    if round == 1 {
                        ", including the handshakes"
                    } else {
                        ", on the open connection"
                    }
                ),
                Err(e) => {
                    eprintln!("probe failed: {e}");
                    std::process::exit(1);
                }
            }
        }
        return;
    }

    let provider = match build(&cfg) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };
    if args.warm {
        let t0 = now_us();
        provider.warm().await;
        println!("warm       {}", ms(now_us() - t0));
    }
    println!("provider   {}", provider.id());
    println!(
        "vision     {}",
        if provider.supports_vision() {
            "on"
        } else {
            "off"
        }
    );

    for run in 1..=args.runs.max(1) {
        let req = ModelRequest {
            system: "You are a concise assistant. Answer directly.".to_string(),
            messages: vec![Message::user(args.prompt.clone())],
            max_tokens: args.max_tokens,
            temperature: 0.0,
        };
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let cancel = CancellationToken::new();
        let on_ctrl_c = cancel.clone();
        let stopper = tokio::spawn(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                on_ctrl_c.cancel();
            }
        });

        println!("\n--- reply {run} ---");
        let started = now_us();
        let printer = tokio::spawn(async move {
            let mut first_at = None;
            let mut last_at = 0u64;
            let mut chars = 0usize;
            let mut pieces = 0u32;
            let mut out = std::io::stdout();
            while let Some(piece) = rx.recv().await {
                let now = now_us();
                first_at.get_or_insert(now);
                last_at = now;
                chars += piece.chars().count();
                pieces += 1;
                let _ = out.write_all(piece.as_bytes());
                let _ = out.flush();
            }
            (first_at, last_at, chars, pieces)
        });
        let result = provider.stream(req, tx, cancel).await;
        let returned = now_us();
        let (first_at, last_at, chars, pieces) = printer.await.unwrap_or((None, 0, 0, 0));
        // The last piece can be printed a moment after `stream` returns.
        let finished = returned.max(last_at);
        stopper.abort();
        println!("\n--- numbers {run} ---");
        match result {
            Err(e) => {
                println!("error            {e}");
                std::process::exit(1);
            }
            Ok(stats) => {
                match first_at {
                    Some(t) => println!("first text       {}", ms(t - started)),
                    None => println!("first text       none arrived"),
                }
                println!("total            {}", ms(finished - started));
                println!("pieces           {pieces} ({chars} characters)");
                let (tokens, how) = if stats.output_tokens > 0 {
                    (stats.output_tokens as f64, "reported by the service")
                } else {
                    (chars as f64 / 4.0, "estimated: characters / 4")
                };
                println!("output tokens    {tokens:.0} ({how})");
                if let Some(t) = first_at {
                    let streaming = last_at.saturating_sub(t) as f64 / 1e6;
                    if streaming > 0.0 && pieces > 1 {
                        println!(
                            "output speed     {:.1} tokens/s after the first text",
                            tokens / streaming
                        );
                    }
                    let whole = (finished - started) as f64 / 1e6;
                    if whole > 0.0 {
                        println!(
                            "                 {:.1} tokens/s over the whole request",
                            tokens / whole
                        );
                    }
                }
                if stats.input_tokens > 0 {
                    println!(
                        "input tokens     {} ({} read from cache)",
                        stats.input_tokens, stats.cached_input_tokens
                    );
                } else {
                    println!("input tokens     not reported");
                }
            }
        }
    }
}
