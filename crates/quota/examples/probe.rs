use chrono::{DateTime, Utc};
use tokencup_quota::default_providers;

fn main() {
    let mut network = false;
    let mut harness = None;
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--network" => network = true,
            "codex" | "claude" | "kimi" | "antigravity" => harness = Some(arg),
            "--help" | "-h" => {
                println!("Usage: probe [--network] [codex|claude|kimi|antigravity]");
                return;
            }
            _ => {
                eprintln!("Usage: probe [--network] [codex|claude|kimi|antigravity]");
                std::process::exit(2);
            }
        }
    }
    let mut found = false;
    for provider in default_providers() {
        let name = provider.harness().as_str();
        if harness.as_deref().is_some_and(|filter| filter != name)
            || (!network && provider.uses_network())
            || !provider.is_available()
        {
            continue;
        }
        found = true;
        match provider.fetch() {
            Ok(snapshots) if snapshots.is_empty() => println!("{name}: no quota found"),
            Ok(snapshots) => {
                for snapshot in snapshots {
                    println!("{name} ({:?})", snapshot.source);
                    if let Some(error) = snapshot.error {
                        println!("  {error}");
                    }
                    for window in snapshot.windows {
                        let reset = window
                            .resets_at_ms
                            .and_then(DateTime::<Utc>::from_timestamp_millis)
                            .map_or_else(|| "—".into(), |time| time.to_rfc3339());
                        println!(
                            "  {}  {:.2}% used  reset {}",
                            window.label, window.used_percent, reset
                        );
                    }
                }
            }
            Err(error) => println!("{name}: {error}"),
        }
    }
    if !found {
        println!("No quota providers available for this selection");
    }
}
