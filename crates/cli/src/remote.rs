use serde_json::Value;
use std::{
    io::{self, BufReader, Read, Write},
    path::Path,
};
use tokencup_collector::remote::{identifier, Receipt, RemoteSource};
use tokencup_model::{Harness, TokenCounts};

#[derive(clap::Args)]
pub struct Args {
    /// agy, codex, claude, opencode, copilot, gemini, pi or omp.
    harness: String,
    /// Stable ID for this invocation. Reuse it when replaying the same output.
    #[arg(long)]
    run_id: String,
    /// Actual model when the result only contains counts.
    #[arg(long)]
    model: Option<String>,
    /// Session ID for streams without one.
    #[arg(long)]
    session: Option<String>,
    /// Original completion time in epoch milliseconds for backfills.
    #[arg(long)]
    at_ms: Option<i64>,
    /// Calling harness and optional thread ID, e.g. codex:thread-id.
    #[arg(long)]
    caller: Option<String>,
    /// Forward original stdout to the next process in a pipeline.
    #[arg(long)]
    tee: bool,
}

struct Input<R>(R, bool);
impl<R: Read> Read for Input<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.0.read(buf)?;
        if self.1 {
            let mut stdout = io::stdout().lock();
            stdout.write_all(&buf[..n])?;
            stdout.flush()?;
        }
        Ok(n)
    }
}

pub fn run(mut args: Args, db: Option<&Path>) -> Result<(), &'static str> {
    let h = Harness::parse(&args.harness);
    if !matches!(
        h,
        Harness::Antigravity
            | Harness::Codex
            | Harness::Claude
            | Harness::Opencode
            | Harness::Copilot
            | Harness::Gemini
            | Harness::Pi
            | Harness::Omp
    ) {
        return Err("unsupported remote format");
    }
    if !identifier(&args.run_id) || args.run_id.len() > 120 {
        return Err("invalid run id");
    }
    if args.caller.as_deref() == Some("codex") {
        if let Ok(id) = std::env::var("CODEX_THREAD_ID") {
            if identifier(&id) && id.len() <= 120 {
                args.caller = Some(format!("codex:{id}"));
            }
        }
    }
    let target = RemoteSource::new(db.ok_or("missing app data directory")?, h);
    let input = BufReader::new(Input(io::stdin().lock(), args.tee));
    let mut decoder = Decoder {
        session: args.session.clone().unwrap_or_else(|| args.run_id.clone()),
        args,
        h,
        seq: 0,
    };
    let mut count = 0;
    for json in serde_json::Deserializer::from_reader(input).into_iter::<Value>() {
        let value = json.map_err(|_| "invalid JSON stream")?;
        for receipt in decoder.decode(&value)? {
            target
                .append(&receipt)
                .map_err(|_| "invalid receipt or unavailable data directory")?;
            count += 1;
        }
    }
    if count == 0 {
        return Err("no completed result with reported token usage");
    }
    Ok(())
}

struct Decoder {
    args: Args,
    h: Harness,
    session: String,
    seq: u64,
}

fn n(v: &Value, k: &str) -> u64 {
    v[k].as_u64().unwrap_or_default()
}

impl Decoder {
    fn decode(&mut self, v: &Value) -> Result<Vec<Receipt>, &'static str> {
        let mut rows = Vec::new();
        let kind = v["type"].as_str().unwrap_or_default();
        let at_ms = self
            .args
            .at_ms
            .unwrap_or_else(|| chrono::Utc::now().timestamp_millis());
        let mut push = |session: Option<&str>,
                        model: Option<&str>,
                        id: Option<&str>,
                        tokens: TokenCounts,
                        failed: bool| {
            if tokens == TokenCounts::default() {
                return;
            }
            self.seq += 1;
            rows.push(Receipt {
                session: session.unwrap_or(&self.session).to_owned(),
                request: id
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("{}:{}", self.args.run_id, self.seq)),
                model: model
                    .or(self.args.model.as_deref())
                    .unwrap_or("unknown")
                    .to_owned(),
                at_ms,
                tokens,
                failed,
                caller: self.args.caller.clone(),
            });
        };
        match self.h {
            Harness::Codex if kind == "thread.started" => {
                self.session = v["thread_id"]
                    .as_str()
                    .ok_or("missing thread id")?
                    .to_owned();
            }
            Harness::Codex if kind == "turn.completed" => {
                let u = &v["usage"];
                let cache_read = n(u, "cached_input_tokens");
                if cache_read > n(u, "input_tokens") {
                    return Err("inconsistent Codex totals");
                }
                push(
                    None,
                    v["model"].as_str(),
                    v["turn_id"].as_str(),
                    TokenCounts {
                        input: n(u, "input_tokens").saturating_sub(cache_read),
                        cache_read,
                        output: n(u, "output_tokens"),
                        reasoning: n(u, "reasoning_output_tokens"),
                        ..Default::default()
                    },
                    false,
                );
            }
            Harness::Antigravity => {
                let r = if v["event"] == "result" {
                    &v["result"]
                } else if v.get("event").is_none() && v["conversation_id"].is_string() {
                    v
                } else {
                    return Ok(rows);
                };
                let u = &r["usage"];
                if !u.is_object() {
                    return Ok(rows);
                }
                if !u["input_tokens"].is_u64() || !u["output_tokens"].is_u64() {
                    return Err("missing agy counts");
                }
                let cache_read = n(u, "cache_read_tokens");
                let input = n(u, "input_tokens");
                let output = n(u, "output_tokens");
                if cache_read > input
                    || u["total_tokens"]
                        .as_u64()
                        .is_some_and(|total| Some(total) != input.checked_add(output))
                {
                    return Err("inconsistent agy totals");
                }
                push(
                    r["conversation_id"].as_str(),
                    r["model"].as_str(),
                    None,
                    TokenCounts {
                        input: input - cache_read,
                        cache_read,
                        output,
                        reasoning: n(u, "thinking_tokens"),
                        ..Default::default()
                    },
                    r["status"] == "ERROR",
                );
            }
            Harness::Claude if kind == "result" => {
                let u = &v["usage"];
                let cache_write_1h = n(&u["cache_creation"], "ephemeral_1h_input_tokens");
                let model = v["modelUsage"]
                    .as_object()
                    .filter(|m| m.len() == 1)
                    .and_then(|m| m.keys().next())
                    .map(String::as_str);
                push(
                    v["session_id"].as_str(),
                    model,
                    v["uuid"].as_str(),
                    TokenCounts {
                        input: n(u, "input_tokens"),
                        output: n(u, "output_tokens"),
                        cache_read: n(u, "cache_read_input_tokens"),
                        cache_write: n(u, "cache_creation_input_tokens")
                            .saturating_sub(cache_write_1h)
                            .max(n(&u["cache_creation"], "ephemeral_5m_input_tokens")),
                        cache_write_1h,
                        ..Default::default()
                    },
                    v["is_error"] == true,
                );
            }
            Harness::Opencode if kind == "step_finish" => {
                let part = &v["part"];
                let u = &part["tokens"];
                let reasoning = n(u, "reasoning");
                push(
                    v["sessionID"].as_str().or(part["sessionID"].as_str()),
                    None,
                    part["id"].as_str(),
                    TokenCounts {
                        input: n(u, "input"),
                        output: n(u, "output").saturating_add(reasoning),
                        reasoning,
                        cache_read: n(&u["cache"], "read"),
                        cache_write: n(&u["cache"], "write"),
                        ..Default::default()
                    },
                    part["reason"] == "error",
                );
            }
            Harness::Gemini => {
                if let Some(models) = v["stats"]["models"].as_object() {
                    for (model, stats) in models {
                        let u = &stats["tokens"];
                        let cache_read = n(u, "cached");
                        let reasoning = n(u, "thoughts");
                        push(
                            v["session_id"].as_str(),
                            Some(model),
                            None,
                            TokenCounts {
                                input: n(u, "prompt").saturating_sub(cache_read),
                                output: n(u, "candidates").saturating_add(reasoning),
                                cache_read,
                                reasoning,
                                ..Default::default()
                            },
                            !v["error"].is_null(),
                        );
                    }
                }
            }
            Harness::Pi | Harness::Omp if kind == "session" => {
                if let Some(id) = v["id"].as_str() {
                    self.session = id.to_owned();
                }
            }
            Harness::Pi | Harness::Omp
                if kind == "message_end" && v["message"]["role"] == "assistant" =>
            {
                let m = &v["message"];
                let u = &m["usage"];
                let cache_write_1h = n(u, "cacheWrite1h");
                push(
                    None,
                    m["model"].as_str(),
                    m["id"].as_str(),
                    TokenCounts {
                        input: n(u, "input"),
                        output: n(u, "output"),
                        reasoning: n(u, "reasoningTokens")
                            .max(n(u, "reasoning"))
                            .min(n(u, "output")),
                        cache_read: n(u, "cacheRead"),
                        cache_write: n(u, "cacheWrite").saturating_sub(cache_write_1h),
                        cache_write_1h,
                    },
                    matches!(m["stopReason"].as_str(), Some("error" | "aborted")),
                );
            }
            Harness::Copilot => {
                if let Some((id, model, tokens, failed)) =
                    tokencup_collector::copilot::remote_usage(v)
                {
                    push(
                        None,
                        (model != "unknown").then_some(model.as_str()),
                        Some(&id),
                        tokens,
                        failed,
                    );
                }
            }
            _ => {}
        }
        Ok(rows)
    }
}
