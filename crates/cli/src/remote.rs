use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    io::{self, BufReader, Read, Write},
    path::Path,
};
use tokencup_collector::remote::{
    compose_turn_and_model, encode_id, encode_model, encode_request_composite, encode_request_id,
    identifier, join_already_encoded_two, ClaudeTurnInput, Receipt, RemoteSource,
};
use tokencup_model::{Harness, TokenCounts};

#[derive(clap::Args)]
pub struct Args {
    /// agy, codex, claude, kimi, gemini, opencode, copilot, codebuddy, workbuddy, grokbuild, mcode, pi, omp or dsh.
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

#[cold]
#[inline(never)]
pub fn run(args: Args, db: Option<&Path>) -> Result<(), &'static str> {
    let tee = args.tee;
    let res = run_inner(args, db);
    if tee && res.is_err() {
        let _ = io::copy(&mut io::stdin().lock(), &mut io::stdout().lock());
    }
    res
}

fn run_inner(mut args: Args, db: Option<&Path>) -> Result<(), &'static str> {
    let h = Harness::parse(&args.harness);
    if !matches!(
        h,
        Harness::Antigravity
            | Harness::Codex
            | Harness::Claude
            | Harness::Kimi
            | Harness::Gemini
            | Harness::Opencode
            | Harness::Copilot
            | Harness::Codebuddy
            | Harness::Workbuddy
            | Harness::Grokbuild
            | Harness::Mcode
            | Harness::Pi
            | Harness::Omp
            | Harness::Dsh
    ) {
        return Err("unsupported remote format");
    }
    if !identifier(&args.run_id)
        || args.run_id.len() > 120
        || args.run_id.starts_with("_e_")
        || args.run_id.starts_with("_h_")
        || args.run_id.contains("._")
    {
        return Err("invalid run id");
    }
    if let Some(ms) = args.at_ms {
        if !(1..253402300800000).contains(&ms) {
            return Err("invalid timestamp");
        }
    }
    if let Some(raw_model) = args.model.as_deref() {
        args.model = Some(encode_model(raw_model).ok_or("invalid model id")?);
    }
    if let Some(raw_sess) = args.session.as_deref() {
        if raw_sess.trim().is_empty() {
            return Err("invalid session id");
        }
        args.session = Some(encode_id(raw_sess).ok_or("invalid session id")?);
    }
    if args.caller.as_deref() == Some("codex") {
        if let Ok(id) = std::env::var("CODEX_THREAD_ID") {
            if !id.trim().is_empty() {
                if let Some(enc) = encode_id(&id) {
                    let combined = format!("codex:{enc}");
                    if identifier(&combined) && combined.len() <= 160 {
                        args.caller = Some(combined);
                    }
                }
            }
        }
    }
    if let Some(raw_caller) = args.caller.as_deref() {
        if !identifier(raw_caller) {
            return Err("invalid caller id");
        }
    }
    let target = RemoteSource::new(db.ok_or("missing app data directory")?, h);
    let input = BufReader::new(Input(io::stdin().lock(), args.tee));
    let mut decoder = Decoder::new(args, h, target.clone());
    let mut count = 0usize;
    for json in serde_json::Deserializer::from_reader(input).into_iter::<Value>() {
        let value = json.map_err(|_| "invalid JSON stream")?;
        for (receipt, auto_seq) in decoder.decode(&value)? {
            target
                .append_with_auto(&receipt, auto_seq)
                .map_err(|_| "invalid receipt or unavailable data directory")?;
            count += 1;
        }
        count += decoder.take_direct_written();
    }
    for (receipt, auto_seq) in decoder.finish() {
        target
            .append_with_auto(&receipt, auto_seq)
            .map_err(|_| "invalid receipt or unavailable data directory")?;
        count += 1;
    }
    count += decoder.take_direct_written();
    if count == 0 {
        return Err("no completed result with reported token usage");
    }
    Ok(())
}

#[derive(Clone)]
struct PendingEntry {
    session: Option<String>,
    model: Option<String>,
    tokens: TokenCounts,
    failed: bool,
    auto_seq: bool,
}

type AgySnapshot = (u64, u64, u64, u64, u64);

#[derive(Default)]
struct AgyConvState {
    init_model: Option<String>,
    disjoint_models: BTreeSet<String>,
    disjoint_unmodeled_init: bool,
    prev: Option<AgySnapshot>,
}

struct Decoder {
    args: Args,
    h: Harness,
    target: RemoteSource,
    session: String,
    init_model: Option<String>,
    session_models: BTreeMap<String, String>,
    seq: u64,
    turn_seq: u64,
    direct_written: usize,
    emit_stderr_metrics: bool,
    // Antigravity isolated per-conversation & per-model state
    agy_active_conv: Option<String>,
    agy_convs: BTreeMap<String, AgyConvState>,
    // Claude stream reset flag (turn ledger persisted atomically in O(1) claude.idx)
    claude_reset_pending: bool,
    // Pi / OMP duplicate response ring buffer
    pi_recent: VecDeque<String>,
    // CodeBuddy / WorkBuddy per-turn stage ledger: (session, request_id) -> stage_id -> entry
    cb_saw_turn_usage: bool,
    cb_live_stages: BTreeMap<(String, bool, String), BTreeMap<String, PendingEntry>>,
    cb_legacy_prev: BTreeMap<String, TokenCounts>,
    // Grok Build buffered streaming frames before terminal end / result
    grok_pending_responses: BTreeMap<String, PendingEntry>,
    grok_pending_messages: BTreeMap<String, PendingEntry>,
    // MCode deduplication across turn.completed and exec.completed
    mcode_failed_turns: BTreeSet<String>,
    mcode_seen_turns: BTreeSet<String>,
    // Kimi --wire & wire.jsonl deduplicated step ledger
    kimi_step_models: BTreeMap<String, String>,
    kimi_steps: BTreeMap<String, PendingEntry>,
    kimi_step_interrupted: bool,
    kimi_anon_seq: u64,
    // DeepSeek Harness seeded fork prefix filter
    dsh_seeded: bool,
    dsh_seed_remaining: Option<u64>,
}

fn n(v: &Value, k: &str) -> u64 {
    v[k].as_u64().unwrap_or_default()
}

fn nonempty(v: &Value) -> Option<&str> {
    v.as_str().filter(|s| !s.trim().is_empty())
}

fn ge_counts(a: TokenCounts, b: TokenCounts) -> bool {
    a.input >= b.input
        && a.output >= b.output
        && a.cache_read >= b.cache_read
        && a.cache_write >= b.cache_write
        && a.cache_write_1h >= b.cache_write_1h
        && a.reasoning >= b.reasoning
}

fn sub_counts(a: TokenCounts, b: TokenCounts) -> TokenCounts {
    let output = a.output.saturating_sub(b.output);
    TokenCounts {
        input: a.input.saturating_sub(b.input),
        output,
        cache_read: a.cache_read.saturating_sub(b.cache_read),
        cache_write: a.cache_write.saturating_sub(b.cache_write),
        cache_write_1h: a.cache_write_1h.saturating_sub(b.cache_write_1h),
        reasoning: a.reasoning.saturating_sub(b.reasoning).min(output),
    }
}

fn decode_gemini_stream_stats(ms: &Value) -> Result<TokenCounts, &'static str> {
    let prompt = n(ms, "input_tokens");
    let cache_read = n(ms, "cached");
    let candidates = n(ms, "output_tokens");
    if cache_read > prompt {
        return Err("inconsistent Gemini totals");
    }
    if let Some(uncached) = ms["input"].as_u64() {
        if uncached != prompt - cache_read {
            return Err("inconsistent Gemini totals");
        }
    }
    let base_total = prompt.saturating_add(candidates);
    let extra = match ms["total_tokens"].as_u64() {
        Some(total) if total > 0 && total < base_total => {
            return Err("inconsistent Gemini totals");
        }
        Some(total) => total.saturating_sub(base_total),
        None => 0,
    };
    Ok(TokenCounts {
        input: prompt - cache_read,
        output: candidates.saturating_add(extra),
        cache_read,
        reasoning: extra,
        ..Default::default()
    })
}

fn codebuddy_tokens(u: &Value) -> Result<TokenCounts, &'static str> {
    let raw_in = n(u, "input_tokens");
    let output = n(u, "output_tokens");
    let cache_read = n(u, "cache_read_input_tokens");
    let cache_write = n(u, "cache_creation_input_tokens");
    let reasoning = n(u, "reasoning_tokens")
        .max(n(u, "thinking_tokens"))
        .max(n(&u["output_tokens_details"], "thinking_tokens"));
    if reasoning > output {
        return Err("inconsistent CodeBuddy totals");
    }
    let cache_sum = cache_read.saturating_add(cache_write);
    let input = if raw_in == 0 && cache_sum > 0 {
        0
    } else if raw_in < cache_sum {
        return Err("inconsistent CodeBuddy totals");
    } else {
        raw_in - cache_sum
    };
    Ok(TokenCounts {
        input,
        output,
        cache_read,
        cache_write,
        reasoning,
        ..Default::default()
    })
}

fn grok_disjoint_usage(u: &Value) -> Result<TokenCounts, &'static str> {
    let input = n(u, "input_tokens");
    let cache_read = n(u, "cache_read_input_tokens");
    let cache_write = n(u, "cache_creation_input_tokens");
    let output = n(u, "output_tokens");
    let reasoning = n(u, "reasoning_tokens")
        .max(n(u, "thinking_tokens"))
        .max(n(&u["output_tokens_details"], "thinking_tokens"));
    if reasoning > output {
        return Err("inconsistent Grok totals");
    }
    if let Some(total) = u["total_tokens"].as_u64() {
        let expected = input
            .checked_add(cache_read)
            .and_then(|s| s.checked_add(cache_write))
            .and_then(|s| s.checked_add(output));
        if Some(total) != expected {
            return Err("inconsistent Grok totals");
        }
    }
    Ok(TokenCounts {
        input,
        output,
        cache_read,
        cache_write,
        reasoning,
        ..Default::default()
    })
}

fn repeated_pi_response(recent: &mut VecDeque<String>, m: &Value) -> bool {
    let Some(resp_id) = nonempty(&m["responseId"]).or_else(|| nonempty(&m["id"])) else {
        return false;
    };
    let u = &m["usage"];
    let key = format!(
        "{resp_id}:{}:{}:{}:{}",
        n(u, "input"),
        n(u, "output"),
        n(u, "cacheRead"),
        n(u, "cacheWrite")
    );
    if recent.contains(&key) {
        return true;
    }
    if recent.len() == 32 {
        recent.pop_front();
    }
    recent.push_back(key);
    false
}

impl Decoder {
    fn new(args: Args, h: Harness, target: RemoteSource) -> Self {
        let session = args.session.clone().unwrap_or_else(|| args.run_id.clone());
        Self {
            args,
            h,
            target,
            session,
            init_model: None,
            session_models: BTreeMap::new(),
            seq: 0,
            turn_seq: 0,
            direct_written: 0,
            emit_stderr_metrics: h == Harness::Claude
                && std::env::var_os("TOKENCUP_DEBUG_INDEX_METRICS").is_some_and(|v| v == "1"),
            agy_active_conv: None,
            agy_convs: BTreeMap::new(),
            claude_reset_pending: false,
            pi_recent: VecDeque::new(),
            cb_saw_turn_usage: false,
            cb_live_stages: BTreeMap::new(),
            cb_legacy_prev: BTreeMap::new(),
            grok_pending_responses: BTreeMap::new(),
            grok_pending_messages: BTreeMap::new(),
            mcode_failed_turns: BTreeSet::new(),
            mcode_seen_turns: BTreeSet::new(),
            kimi_step_models: BTreeMap::new(),
            kimi_steps: BTreeMap::new(),
            kimi_step_interrupted: false,
            kimi_anon_seq: 0,
            dsh_seeded: false,
            dsh_seed_remaining: None,
        }
    }

    fn take_direct_written(&mut self) -> usize {
        std::mem::take(&mut self.direct_written)
    }

    fn now_ms(&self) -> i64 {
        self.args
            .at_ms
            .unwrap_or_else(|| chrono::Utc::now().timestamp_millis())
    }

    fn record_session_init(&mut self, raw_sid: Option<&str>, raw_model: Option<&str>) {
        let sid = raw_sid.and_then(encode_id);
        let model = raw_model.and_then(encode_model);
        if let Some(ref s) = sid {
            self.session = s.clone();
        }
        if let Some(m) = model {
            let target_sid = sid.unwrap_or_else(|| self.session.clone());
            self.session_models.insert(target_sid, m.clone());
            self.init_model = Some(m);
        }
    }

    /// Build a receipt using already-encoded `session` and `encoded_request`, preserving
    /// authoritative parser provenance (`auto_seq == true` iff the request key was synthesized
    /// because the upstream stream lacked an explicit request/turn/message ID).
    #[allow(clippy::too_many_arguments)]
    fn build_receipt_encoded_auto(
        &mut self,
        at_ms: i64,
        encoded_session: Option<String>,
        model: Option<String>,
        encoded_request: Option<String>,
        auto_seq: bool,
        tokens: TokenCounts,
        failed: bool,
    ) -> Option<(Receipt, bool)> {
        if tokens == TokenCounts::default() {
            return None;
        }
        self.seq += 1;
        let is_auto = auto_seq || encoded_request.is_none();
        let session = encoded_session.unwrap_or_else(|| self.session.clone());
        let request =
            encoded_request.unwrap_or_else(|| format!("{}:{}", self.args.run_id, self.seq));
        let model = model
            .or_else(|| self.session_models.get(&session).cloned())
            .or_else(|| self.init_model.clone())
            .or_else(|| self.args.model.clone())
            .unwrap_or_else(|| "unknown".to_owned());
        Some((
            Receipt {
                session,
                request,
                model,
                at_ms,
                tokens,
                failed,
                caller: self.args.caller.clone(),
            },
            is_auto,
        ))
    }

    fn build_receipt_encoded(
        &mut self,
        at_ms: i64,
        encoded_session: Option<String>,
        model: Option<String>,
        encoded_request: Option<String>,
        tokens: TokenCounts,
        failed: bool,
    ) -> Option<(Receipt, bool)> {
        let is_auto = encoded_request.is_none();
        self.build_receipt_encoded_auto(
            at_ms,
            encoded_session,
            model,
            encoded_request,
            is_auto,
            tokens,
            failed,
        )
    }

    fn build_receipt(
        &mut self,
        at_ms: i64,
        raw_session: Option<&str>,
        model: Option<String>,
        raw_id: Option<&str>,
        tokens: TokenCounts,
        failed: bool,
    ) -> Option<(Receipt, bool)> {
        let enc_sess = raw_session.and_then(encode_id);
        let enc_req = raw_id.and_then(encode_request_id);
        let is_auto = enc_req.is_none();
        self.build_receipt_encoded_auto(at_ms, enc_sess, model, enc_req, is_auto, tokens, failed)
    }

    fn finish(&mut self) -> Vec<(Receipt, bool)> {
        let at_ms = self.now_ms();
        let mut rows = Vec::new();
        for ((sess, req_auto, req_id), stages) in std::mem::take(&mut self.cb_live_stages) {
            for (stage_id, entry) in stages {
                let id = join_already_encoded_two(&req_id, &stage_id);
                if let Some(r) = self.build_receipt_encoded_auto(
                    at_ms,
                    Some(sess.clone()),
                    entry.model,
                    id,
                    req_auto || entry.auto_seq,
                    entry.tokens,
                    true,
                ) {
                    rows.push(r);
                }
            }
        }
        for (msg_id, entry) in std::mem::take(&mut self.grok_pending_responses) {
            if let Some(r) = self.build_receipt_encoded_auto(
                at_ms,
                entry.session,
                entry.model,
                Some(msg_id),
                entry.auto_seq,
                entry.tokens,
                entry.failed,
            ) {
                rows.push(r);
            }
        }
        for (msg_id, entry) in std::mem::take(&mut self.grok_pending_messages) {
            if let Some(r) = self.build_receipt_encoded_auto(
                at_ms,
                entry.session,
                entry.model,
                Some(msg_id),
                entry.auto_seq,
                entry.tokens,
                entry.failed,
            ) {
                rows.push(r);
            }
        }
        for (key, mut entry) in std::mem::take(&mut self.kimi_steps) {
            if entry.model.is_none() {
                entry.model = self.kimi_step_models.get(&key).cloned();
            }
            let req = (!entry.auto_seq).then_some(key);
            if let Some(r) = self.build_receipt_encoded_auto(
                at_ms,
                entry.session,
                entry.model,
                req,
                entry.auto_seq,
                entry.tokens,
                entry.failed,
            ) {
                rows.push(r);
            }
        }
        rows
    }

    fn decode(&mut self, v: &Value) -> Result<Vec<(Receipt, bool)>, &'static str> {
        let mut rows = Vec::new();
        let kind = v["type"].as_str().unwrap_or_default();
        let at_ms = self.now_ms();
        match self.h {
            Harness::Codex if kind == "thread.started" => {
                self.session = nonempty(&v["thread_id"])
                    .and_then(encode_id)
                    .ok_or("missing thread id")?;
            }
            Harness::Codex if kind == "turn.completed" => {
                let u = &v["usage"];
                let input_total = n(u, "input_tokens");
                let cache_read = n(u, "cached_input_tokens");
                let cache_write = n(u, "cache_write_input_tokens");
                let output = n(u, "output_tokens");
                let reasoning = n(u, "reasoning_output_tokens");
                if cache_read.saturating_add(cache_write) > input_total || reasoning > output {
                    return Err("inconsistent Codex totals");
                }
                if let Some(r) = self.build_receipt(
                    at_ms,
                    nonempty(&v["thread_id"]),
                    nonempty(&v["model"]).and_then(encode_model),
                    nonempty(&v["turn_id"]),
                    TokenCounts {
                        input: input_total - cache_read - cache_write,
                        cache_read,
                        cache_write,
                        output,
                        reasoning,
                        ..Default::default()
                    },
                    false,
                ) {
                    rows.push(r);
                }
            }
            Harness::Antigravity => {
                let event = v["event"].as_str();
                if event == Some("init") {
                    let conv_key = nonempty(&v["conversation_id"])
                        .or_else(|| nonempty(&v["init"]["conversation_id"]))
                        .and_then(encode_id)
                        .unwrap_or_else(|| self.session.clone());
                    self.agy_active_conv = Some(conv_key.clone());
                    let st = self.agy_convs.entry(conv_key).or_default();
                    st.disjoint_unmodeled_init = false;
                    if let Some(m) = nonempty(&v["init"]["model"]).and_then(encode_model) {
                        st.init_model = Some(m);
                    }
                    return Ok(rows);
                }
                if event == Some("step_update") {
                    let u = &v["step_update"]["usage"];
                    if u.is_object() && n(u, "cache_read_tokens") > n(u, "input_tokens") {
                        let conv_key = nonempty(&v["conversation_id"])
                            .or_else(|| nonempty(&v["step_update"]["conversation_id"]))
                            .and_then(encode_id)
                            .or_else(|| self.agy_active_conv.clone())
                            .unwrap_or_else(|| self.session.clone());
                        let st = self.agy_convs.entry(conv_key).or_default();
                        let step_model = nonempty(&v["step_update"]["model"])
                            .or_else(|| nonempty(&v["model"]))
                            .and_then(encode_model)
                            .or_else(|| st.init_model.clone());
                        if let Some(m) = step_model {
                            st.disjoint_models.insert(m);
                        } else {
                            st.disjoint_unmodeled_init = true;
                        }
                    }
                    return Ok(rows);
                }
                let r = if event == Some("result") {
                    &v["result"]
                } else if event.is_none() && v["conversation_id"].is_string() {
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
                let raw_in = n(u, "input_tokens");
                let raw_out = n(u, "output_tokens");
                let raw_think = n(u, "thinking_tokens");
                let raw_cache = n(u, "cache_read_tokens");
                let explicit_total = u["total_tokens"].as_u64();
                if raw_think > raw_out
                    || explicit_total.is_some_and(|tot| Some(tot) != raw_in.checked_add(raw_out))
                {
                    return Err("inconsistent agy totals");
                }
                let conv = nonempty(&r["conversation_id"])
                    .or_else(|| nonempty(&v["conversation_id"]))
                    .and_then(encode_id)
                    .or_else(|| self.agy_active_conv.clone())
                    .unwrap_or_else(|| self.session.clone());
                let turns = r["num_turns"].as_u64().unwrap_or(0);
                let explicit_model = nonempty(&r["model"])
                    .or_else(|| nonempty(&v["model"]))
                    .and_then(encode_model);
                let (effective_model, disjoint, (d_in, d_out, d_think, d_cache)) = {
                    let st = self.agy_convs.entry(conv.clone()).or_default();
                    let deltas = match st.prev {
                        Some((p_turns, p_in, p_out, p_think, p_cache))
                            if (turns == 0 || turns >= p_turns)
                                && raw_in >= p_in
                                && raw_out >= p_out
                                && raw_think >= p_think
                                && raw_cache >= p_cache =>
                        {
                            (
                                raw_in - p_in,
                                raw_out - p_out,
                                raw_think - p_think,
                                raw_cache - p_cache,
                            )
                        }
                        _ => (raw_in, raw_out, raw_think, raw_cache),
                    };
                    if raw_in > 0 || raw_out > 0 || raw_cache > 0 {
                        st.prev = Some((turns, raw_in, raw_out, raw_think, raw_cache));
                    }
                    let eff_model = explicit_model
                        .or_else(|| st.init_model.clone())
                        .or_else(|| self.args.model.clone());
                    let lower = eff_model.as_deref().map(str::to_ascii_lowercase);
                    let is_claude = lower.as_deref().is_some_and(|m| m.contains("claude-"));
                    let is_known_inclusive =
                        lower.as_deref().is_some_and(|m| m.contains("gemini-"));
                    let step_disjoint = eff_model
                        .as_deref()
                        .is_some_and(|m| st.disjoint_models.contains(m))
                        || (!is_known_inclusive
                            && eff_model.is_none()
                            && st.disjoint_unmodeled_init);
                    let is_disjoint = is_claude
                        || step_disjoint
                        || (deltas.3 > deltas.0 && explicit_total.is_some());
                    (eff_model, is_disjoint, deltas)
                };
                if d_think > d_out || (!disjoint && d_cache > d_in) {
                    return Err("inconsistent agy totals");
                }
                let input = if disjoint { d_in } else { d_in - d_cache };
                let failed = r["status"].as_str().is_some_and(|s| s != "SUCCESS");
                if let Some(rec) = self.build_receipt_encoded(
                    at_ms,
                    Some(conv),
                    effective_model,
                    None,
                    TokenCounts {
                        input,
                        cache_read: d_cache,
                        output: d_out,
                        reasoning: d_think,
                        ..Default::default()
                    },
                    failed,
                ) {
                    rows.push(rec);
                }
            }
            Harness::Claude => {
                if kind == "system" && v["subtype"] == "init" {
                    self.record_session_init(nonempty(&v["session_id"]), nonempty(&v["model"]));
                    return Ok(rows);
                }
                if kind == "conversation_reset" {
                    self.claude_reset_pending = true;
                    if let Some(sid) = nonempty(&v["new_conversation_id"])
                        .or_else(|| nonempty(&v["session_id"]))
                        .and_then(encode_id)
                    {
                        self.session = sid;
                    }
                    return Ok(rows);
                }
                if kind != "result" {
                    return Ok(rows);
                }
                let sess = nonempty(&v["session_id"])
                    .and_then(encode_id)
                    .unwrap_or_else(|| self.session.clone());
                let failed = v["is_error"] == true
                    || v["subtype"]
                        .as_str()
                        .is_some_and(|s| s.starts_with("error_"));
                let base_req = nonempty(&v["uuid"]).and_then(encode_request_id);
                let u = &v["usage"];
                let cw1h = n(&u["cache_creation"], "ephemeral_1h_input_tokens");
                let cw = n(u, "cache_creation_input_tokens")
                    .saturating_sub(cw1h)
                    .max(n(&u["cache_creation"], "ephemeral_5m_input_tokens"));
                let out = n(u, "output_tokens");
                let think = n(&u["output_tokens_details"], "thinking_tokens");
                if think > out {
                    return Err("inconsistent Claude totals");
                }
                let main_tokens = TokenCounts {
                    input: n(u, "input_tokens"),
                    output: out,
                    reasoning: think,
                    cache_read: n(u, "cache_read_input_tokens"),
                    cache_write: cw,
                    cache_write_1h: cw1h,
                };
                let fallback_model = self
                    .session_models
                    .get(&sess)
                    .cloned()
                    .or_else(|| self.init_model.clone())
                    .or_else(|| self.args.model.clone());
                let model_map = v["modelUsage"]
                    .as_object()
                    .or_else(|| v["model_usage"].as_object());
                let mut current_models: BTreeMap<String, TokenCounts> = BTreeMap::new();
                if let Some(map) = model_map {
                    for (raw_key, mu) in map {
                        let m_out = n(mu, "outputTokens");
                        let m_think = n(mu, "thinkingTokens");
                        if m_think > m_out {
                            return Err("inconsistent Claude totals");
                        }
                        let m_cw1h = n(mu, "cacheCreationEphemeral1hInputTokens");
                        let m_cw = n(mu, "cacheCreationInputTokens")
                            .saturating_sub(m_cw1h)
                            .max(n(mu, "cacheCreationEphemeral5mInputTokens"));
                        let counts = TokenCounts {
                            input: n(mu, "inputTokens"),
                            output: m_out,
                            reasoning: m_think,
                            cache_read: n(mu, "cacheReadInputTokens"),
                            cache_write: m_cw,
                            cache_write_1h: m_cw1h,
                        };
                        if counts.total() > 0 {
                            let name = nonempty(&mu["canonicalModel"])
                                .and_then(encode_model)
                                .or_else(|| encode_model(raw_key))
                                .or_else(|| fallback_model.clone())
                                .unwrap_or_else(|| "unknown".to_owned());
                            current_models.entry(name).or_default().add(&counts);
                        }
                    }
                }
                let reset_epoch = std::mem::take(&mut self.claude_reset_pending);
                if !current_models.is_empty() {
                    self.turn_seq += 1;
                    let (turn_id, has_explicit_id) = match base_req {
                        Some(id) => (id, true),
                        None => (format!("{}:{}", self.args.run_id, self.turn_seq), false),
                    };
                    let (written, metrics) = self
                        .target
                        .record_claude_turn(&ClaudeTurnInput {
                            session: &sess,
                            turn_id: &turn_id,
                            has_explicit_id,
                            reset_epoch,
                            at_ms,
                            caller: self.args.caller.as_deref(),
                            fallback_model: fallback_model.as_deref(),
                            failed,
                            main_tokens,
                            cum_models: current_models,
                        })
                        .map_err(|_| "invalid receipt or unavailable data directory")?;
                    self.direct_written += written;
                    if self.emit_stderr_metrics {
                        if let Ok(line) = serde_json::to_string(&metrics) {
                            eprintln!("tokencup-index-metrics:{line}");
                        }
                    }
                } else {
                    let single_model = model_map
                        .filter(|m| m.len() == 1)
                        .and_then(|m| m.keys().next())
                        .and_then(|k| encode_model(k));
                    if let Some(rec) = self.build_receipt_encoded(
                        at_ms,
                        Some(sess),
                        single_model,
                        base_req,
                        main_tokens,
                        failed,
                    ) {
                        rows.push(rec);
                    }
                }
            }
            Harness::Opencode if kind == "step_finish" => {
                let part = &v["part"];
                let u = &part["tokens"];
                let reasoning = n(u, "reasoning");
                let sess = nonempty(&v["sessionID"]).or_else(|| nonempty(&part["sessionID"]));
                let model = nonempty(&part["modelID"])
                    .or_else(|| nonempty(&part["model"]["modelID"]))
                    .or_else(|| nonempty(&part["model"]))
                    .or_else(|| nonempty(&v["modelID"]))
                    .or_else(|| nonempty(&v["model"]))
                    .and_then(encode_model);
                if let Some(rec) = self.build_receipt(
                    at_ms,
                    sess,
                    model,
                    nonempty(&part["id"]),
                    TokenCounts {
                        input: n(u, "input"),
                        output: n(u, "output").saturating_add(reasoning),
                        reasoning,
                        cache_read: n(&u["cache"], "read"),
                        cache_write: n(&u["cache"], "write"),
                        ..Default::default()
                    },
                    part["reason"] == "error",
                ) {
                    rows.push(rec);
                }
            }
            Harness::Opencode
                if v["messages"].is_array()
                    && (v["info"]["id"].is_string() || v["sessionID"].is_string()) =>
            {
                let sess = nonempty(&v["info"]["id"]).or_else(|| nonempty(&v["sessionID"]));
                for msg in v["messages"].as_array().into_iter().flatten() {
                    let info = if msg["info"].is_object() {
                        &msg["info"]
                    } else {
                        msg
                    };
                    let role = info["role"].as_str().unwrap_or_default();
                    if !matches!(role, "assistant" | "compaction") || !info["tokens"].is_object() {
                        continue;
                    }
                    let status = info["status"].as_str();
                    let failed = !info["error"].is_null()
                        || matches!(
                            status,
                            Some("failed" | "error" | "aborted" | "cancelled" | "canceled")
                        );
                    let completed =
                        info["time"]["completed"].is_i64() || status == Some("completed") || failed;
                    if !completed {
                        continue;
                    }
                    let u = &info["tokens"];
                    let reasoning = n(u, "reasoning");
                    let model = nonempty(&info["modelID"])
                        .or_else(|| nonempty(&info["model"]))
                        .or_else(|| nonempty(&info["model"]["id"]))
                        .or_else(|| nonempty(&info["model"]["modelID"]))
                        .and_then(encode_model);
                    if let Some(rec) = self.build_receipt(
                        at_ms,
                        sess,
                        model,
                        nonempty(&info["id"]),
                        TokenCounts {
                            input: n(u, "input"),
                            output: n(u, "output").saturating_add(reasoning),
                            reasoning,
                            cache_read: n(&u["cache"], "read"),
                            cache_write: n(&u["cache"], "write"),
                            ..Default::default()
                        },
                        failed,
                    ) {
                        rows.push(rec);
                    }
                }
            }
            Harness::Gemini => {
                if kind == "init" {
                    self.record_session_init(nonempty(&v["session_id"]), nonempty(&v["model"]));
                    return Ok(rows);
                }
                let failed = !v["error"].is_null() || v["status"] == "error";
                let enc_sess = nonempty(&v["session_id"]).and_then(encode_id);
                if let Some(models) = v["stats"]["models"].as_object().filter(|m| !m.is_empty()) {
                    let multi = models.len() > 1;
                    let explicit_base = nonempty(&v["response_id"])
                        .or_else(|| nonempty(&v["id"]))
                        .and_then(encode_request_id);
                    let auto_turn_base = if explicit_base.is_none() && multi {
                        self.turn_seq += 1;
                        Some(format!("{}:{}", self.args.run_id, self.turn_seq))
                    } else {
                        None
                    };
                    for (model, stats) in models {
                        let tokens = if stats["tokens"].is_object() {
                            let u = &stats["tokens"];
                            let prompt = n(u, "prompt");
                            let cache_read = n(u, "cached");
                            if cache_read > prompt {
                                return Err("inconsistent Gemini totals");
                            }
                            let candidates = n(u, "candidates");
                            let reasoning = n(u, "thoughts");
                            if let Some(total) = u["total"].as_u64().filter(|&t| t > 0) {
                                if total
                                    < prompt.saturating_add(candidates).saturating_add(reasoning)
                                {
                                    return Err("inconsistent Gemini totals");
                                }
                            }
                            TokenCounts {
                                input: prompt - cache_read,
                                output: candidates.saturating_add(reasoning),
                                cache_read,
                                reasoning,
                                ..Default::default()
                            }
                        } else if stats["input_tokens"].is_u64() || stats["output_tokens"].is_u64()
                        {
                            decode_gemini_stream_stats(stats)?
                        } else {
                            continue;
                        };
                        let clean_m = encode_model(model);
                        let (req_id, auto_seq) = match (&explicit_base, multi) {
                            (Some(b), true) => {
                                let model_key = clean_m.as_deref().unwrap_or(model.as_str());
                                (compose_turn_and_model(b, model_key), false)
                            }
                            (Some(b), false) => (Some(b.clone()), false),
                            (None, true) => {
                                let model_key = clean_m.as_deref().unwrap_or(model.as_str());
                                let turn_base = auto_turn_base
                                    .as_deref()
                                    .unwrap_or(self.args.run_id.as_str());
                                (compose_turn_and_model(turn_base, model_key), true)
                            }
                            (None, false) => (None, true),
                        };
                        if let Some(rec) = self.build_receipt_encoded_auto(
                            at_ms,
                            enc_sess.clone(),
                            clean_m,
                            req_id,
                            auto_seq,
                            tokens,
                            failed,
                        ) {
                            rows.push(rec);
                        }
                    }
                } else if kind == "result"
                    && (v["stats"]["input_tokens"].is_u64() || v["stats"]["output_tokens"].is_u64())
                {
                    let tokens = decode_gemini_stream_stats(&v["stats"])?;
                    let req_id = nonempty(&v["response_id"])
                        .or_else(|| nonempty(&v["id"]))
                        .and_then(encode_request_id);
                    if let Some(rec) =
                        self.build_receipt_encoded(at_ms, enc_sess, None, req_id, tokens, failed)
                    {
                        rows.push(rec);
                    }
                }
            }
            Harness::Pi | Harness::Omp if kind == "session" => {
                if let Some(id) = nonempty(&v["id"]).and_then(encode_id) {
                    self.session = id;
                }
            }
            Harness::Pi | Harness::Omp if kind == "response" && v["command"] == "get_state" => {
                if let Some(id) = nonempty(&v["data"]["sessionId"]).and_then(encode_id) {
                    self.session = id;
                }
            }
            Harness::Pi | Harness::Omp
                if matches!(kind, "message_end" | "message")
                    && v["message"]["role"] == "assistant" =>
            {
                let m = &v["message"];
                if repeated_pi_response(&mut self.pi_recent, m) {
                    return Ok(rows);
                }
                let u = &m["usage"];
                let cache_write_1h = n(u, "cacheWrite1h");
                let raw_id = nonempty(&m["id"])
                    .or_else(|| nonempty(&m["responseId"]))
                    .or_else(|| nonempty(&v["id"]));
                let model = nonempty(&m["responseModel"])
                    .or_else(|| nonempty(&m["model"]))
                    .and_then(encode_model);
                if let Some(rec) = self.build_receipt(
                    at_ms,
                    None,
                    model,
                    raw_id,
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
                    matches!(m["stopReason"].as_str(), Some("error" | "aborted"))
                        || m["isError"] == true,
                ) {
                    rows.push(rec);
                }
            }
            Harness::Pi | Harness::Omp
                if (matches!(kind, "compaction" | "branch_summary")
                    || (self.h == Harness::Omp && kind == "model_usage"))
                    && v["usage"].is_object() =>
            {
                let u = &v["usage"];
                let cache_write_1h = n(u, "cacheWrite1h");
                let model = nonempty(&v["responseModel"])
                    .or_else(|| nonempty(&v["model"]))
                    .and_then(encode_model);
                if let Some(rec) = self.build_receipt(
                    at_ms,
                    None,
                    model,
                    nonempty(&v["id"]),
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
                    v["isError"] == true,
                ) {
                    rows.push(rec);
                }
            }
            Harness::Copilot => {
                if kind == "session.start" {
                    if let Some(id) = nonempty(&v["data"]["sessionId"])
                        .or_else(|| nonempty(&v["sessionId"]))
                        .and_then(encode_id)
                    {
                        self.session = id;
                    }
                    return Ok(rows);
                }
                if let Some((id, model, tokens, failed)) =
                    tokencup_collector::copilot::remote_usage(v)
                {
                    let sess = nonempty(&v["sessionId"])
                        .or_else(|| nonempty(&v["data"]["sessionId"]))
                        .or_else(|| nonempty(&v["data"]["sourceSessionId"]));
                    if let Some(rec) = self.build_receipt(
                        at_ms,
                        sess,
                        encode_model(&model),
                        Some(&id),
                        tokens,
                        failed,
                    ) {
                        rows.push(rec);
                    }
                }
            }
            Harness::Codebuddy | Harness::Workbuddy => {
                if kind == "system" && v["subtype"] == "init" {
                    self.record_session_init(nonempty(&v["session_id"]), nonempty(&v["model"]));
                    return Ok(rows);
                }
                if kind == "system" && v["subtype"] == "usage_update" {
                    let tu = &v["_meta"]["codebuddy.ai/turnUsage"];
                    if tu.is_object() {
                        self.cb_saw_turn_usage = true;
                        let sess = nonempty(&v["session_id"])
                            .and_then(encode_id)
                            .unwrap_or_else(|| self.session.clone());
                        let explicit_req = nonempty(&tu["requestId"])
                            .or_else(|| nonempty(&v["_requestId"]))
                            .or_else(|| nonempty(&v["_meta"]["codebuddy.ai/requestId"]))
                            .and_then(encode_request_id);
                        let req_auto = explicit_req.is_none();
                        let req_id =
                            explicit_req.unwrap_or_else(|| format!("{}:cb", self.args.run_id));
                        if tu["kind"] == "stage" {
                            let st = &tu["stage"];
                            if st["source"] == "model" && st["usage"].is_object() {
                                let tokens = codebuddy_tokens(&st["usage"])?;
                                if tokens.total() > 0 {
                                    let explicit_st = nonempty(&st["id"])
                                        .or_else(|| nonempty(&st["messageId"]))
                                        .and_then(encode_request_id);
                                    let st_auto = explicit_st.is_none();
                                    let st_id = explicit_st
                                        .unwrap_or_else(|| format!("auto:s{}", self.seq + 1));
                                    let model = nonempty(&st["model"]).and_then(encode_model);
                                    let slot = self
                                        .cb_live_stages
                                        .entry((sess, req_auto, req_id))
                                        .or_default();
                                    slot.insert(
                                        st_id,
                                        PendingEntry {
                                            session: None,
                                            model,
                                            tokens,
                                            failed: false,
                                            auto_seq: st_auto,
                                        },
                                    );
                                }
                            }
                        }
                    }
                    return Ok(rows);
                }
                if kind == "result" {
                    let sess = nonempty(&v["session_id"])
                        .and_then(encode_id)
                        .unwrap_or_else(|| self.session.clone());
                    let failed = v["is_error"] == true
                        || v["subtype"].as_str().is_some_and(|s| s != "success");
                    let tu = &v["_meta"]["codebuddy.ai/turnUsage"];
                    if tu.is_object() {
                        self.cb_saw_turn_usage = true;
                        let explicit_req = nonempty(&tu["requestId"])
                            .or_else(|| nonempty(&v["_requestId"]))
                            .or_else(|| nonempty(&v["_meta"]["codebuddy.ai/requestId"]))
                            .and_then(encode_request_id);
                        let req_auto = explicit_req.is_none();
                        let req_id =
                            explicit_req.unwrap_or_else(|| format!("{}:cb", self.args.run_id));
                        let mut stages = self
                            .cb_live_stages
                            .remove(&(sess.clone(), req_auto, req_id.clone()))
                            .unwrap_or_default();
                        for st in tu["stages"].as_array().into_iter().flatten() {
                            if st["source"] == "model" && st["usage"].is_object() {
                                let tokens = codebuddy_tokens(&st["usage"])?;
                                if tokens.total() > 0 {
                                    let explicit_st = nonempty(&st["id"])
                                        .or_else(|| nonempty(&st["messageId"]))
                                        .and_then(encode_request_id);
                                    let st_auto = explicit_st.is_none();
                                    let st_id = explicit_st
                                        .unwrap_or_else(|| format!("auto:s{}", stages.len() + 1));
                                    let model = nonempty(&st["model"]).and_then(encode_model);
                                    stages.insert(
                                        st_id,
                                        PendingEntry {
                                            session: None,
                                            model,
                                            tokens,
                                            failed,
                                            auto_seq: st_auto,
                                        },
                                    );
                                }
                            }
                        }
                        if !stages.is_empty() {
                            for (st_id, entry) in stages {
                                let id = join_already_encoded_two(&req_id, &st_id);
                                if let Some(rec) = self.build_receipt_encoded_auto(
                                    at_ms,
                                    Some(sess.clone()),
                                    entry.model,
                                    id,
                                    req_auto || entry.auto_seq,
                                    entry.tokens,
                                    failed,
                                ) {
                                    rows.push(rec);
                                }
                            }
                        } else if tu["total"]["usage"].is_object() {
                            let tokens = codebuddy_tokens(&tu["total"]["usage"])?;
                            if let Some(rec) = self.build_receipt_encoded_auto(
                                at_ms,
                                Some(sess),
                                None,
                                (!req_auto).then_some(req_id),
                                req_auto,
                                tokens,
                                failed,
                            ) {
                                rows.push(rec);
                            }
                        }
                    } else if !self.cb_saw_turn_usage && v["usage"].is_object() {
                        let cumulative = codebuddy_tokens(&v["usage"])?;
                        let delta = match self.cb_legacy_prev.get(&sess).copied() {
                            Some(prev) if ge_counts(cumulative, prev) => {
                                sub_counts(cumulative, prev)
                            }
                            _ => cumulative,
                        };
                        if cumulative.total() > 0 {
                            self.cb_legacy_prev.insert(sess.clone(), cumulative);
                        }
                        let req_id = nonempty(&v["_requestId"])
                            .or_else(|| nonempty(&v["uuid"]))
                            .and_then(encode_request_id);
                        if let Some(rec) = self.build_receipt_encoded(
                            at_ms,
                            Some(sess),
                            nonempty(&v["model"]).and_then(encode_model),
                            req_id,
                            delta,
                            failed,
                        ) {
                            rows.push(rec);
                        }
                    }
                }
            }
            Harness::Grokbuild => {
                if kind == "system" && v["subtype"] == "init" {
                    self.record_session_init(nonempty(&v["session_id"]), nonempty(&v["model"]));
                    return Ok(rows);
                }
                if kind == "usage" && v["usage"].is_object() {
                    let tokens = grok_disjoint_usage(&v["usage"])?;
                    if tokens.total() > 0 {
                        let explicit_msg = nonempty(&v["messageId"]).and_then(encode_request_id);
                        let msg_auto = explicit_msg.is_none();
                        let key = explicit_msg.unwrap_or_else(|| {
                            format!(
                                "{}:u{}",
                                self.args.run_id,
                                self.grok_pending_responses.len() + 1
                            )
                        });
                        let failed = matches!(
                            v["stopReason"].as_str(),
                            Some("error" | "cancelled" | "canceled" | "aborted" | "refusal")
                        );
                        self.grok_pending_responses.insert(
                            key,
                            PendingEntry {
                                session: nonempty(&v["sessionId"]).and_then(encode_id),
                                model: nonempty(&v["model"]).and_then(encode_model),
                                tokens,
                                failed,
                                auto_seq: msg_auto,
                            },
                        );
                    }
                    return Ok(rows);
                }
                if kind == "assistant" && v["message"]["usage"].is_object() {
                    let m = &v["message"];
                    if let Some(msg_id) = nonempty(&m["id"]).and_then(encode_request_id) {
                        let tokens = grok_disjoint_usage(&m["usage"])?;
                        if tokens.total() > 0 {
                            let failed = matches!(
                                m["stop_reason"].as_str(),
                                Some("error" | "cancelled" | "canceled" | "aborted" | "refusal")
                            );
                            self.grok_pending_messages.insert(
                                msg_id,
                                PendingEntry {
                                    session: nonempty(&v["session_id"]).and_then(encode_id),
                                    model: nonempty(&m["model"]).and_then(encode_model),
                                    tokens,
                                    failed,
                                    auto_seq: false,
                                },
                            );
                        }
                    }
                    return Ok(rows);
                }
                let is_json_envelope = kind.is_empty()
                    && (v["usage"].is_object() || v["modelUsage"].is_object())
                    && (v["sessionId"].is_string()
                        || v["requestId"].is_string()
                        || v["stopReason"].is_string());
                if matches!(kind, "end" | "error" | "result") || is_json_envelope {
                    let enc_sess = nonempty(&v["sessionId"])
                        .or_else(|| nonempty(&v["session_id"]))
                        .and_then(encode_id);
                    let resolved_sess = enc_sess.clone().unwrap_or_else(|| self.session.clone());
                    let base_req = nonempty(&v["requestId"]).and_then(encode_request_id);
                    let failed = kind == "error"
                        || v["is_error"] == true
                        || v["subtype"]
                            .as_str()
                            .is_some_and(|s| s.starts_with("error_"))
                        || matches!(
                            v["stopReason"].as_str().or(v["stop_reason"].as_str()),
                            Some("error" | "cancelled" | "canceled" | "aborted" | "refusal")
                        );
                    let top_tokens = if v["usage"].is_object() {
                        Some(grok_disjoint_usage(&v["usage"])?)
                    } else {
                        None
                    };
                    let mut models: BTreeMap<String, TokenCounts> = BTreeMap::new();
                    if let Some(map) = v["modelUsage"].as_object() {
                        for (raw_key, mu) in map {
                            let out = n(mu, "outputTokens");
                            let think = n(mu, "reasoningTokens").max(n(mu, "thinkingTokens"));
                            if think > out {
                                return Err("inconsistent Grok totals");
                            }
                            let counts = TokenCounts {
                                input: n(mu, "inputTokens"),
                                output: out,
                                reasoning: think,
                                cache_read: n(mu, "cacheReadInputTokens")
                                    .max(n(mu, "cachedReadTokens")),
                                cache_write: n(mu, "cacheCreationInputTokens")
                                    .max(n(mu, "cachedWriteTokens")),
                                ..Default::default()
                            };
                            if counts.total() > 0 {
                                let name = encode_model(raw_key)
                                    .or_else(|| self.session_models.get(&resolved_sess).cloned())
                                    .or_else(|| self.init_model.clone())
                                    .or_else(|| self.args.model.clone())
                                    .unwrap_or_else(|| "unknown".to_owned());
                                models.entry(name).or_default().add(&counts);
                            }
                        }
                    }
                    if !models.is_empty() {
                        self.grok_pending_responses.clear();
                        self.grok_pending_messages.clear();
                        let multi = models.len() > 1;
                        self.turn_seq += 1;
                        let base_is_auto = base_req.is_none();
                        let turn_base = base_req
                            .clone()
                            .unwrap_or_else(|| format!("{}:t{}", self.args.run_id, self.turn_seq));
                        for (m_name, mut counts) in models {
                            if !multi {
                                if let Some(top) = top_tokens {
                                    if counts.reasoning == 0 && top.reasoning > 0 {
                                        counts.reasoning = top.reasoning.min(counts.output);
                                    }
                                }
                            }
                            let req_id = if !multi {
                                base_req.clone()
                            } else {
                                compose_turn_and_model(&turn_base, &m_name)
                            };
                            let model_opt = (m_name != "unknown").then_some(m_name);
                            if let Some(rec) = self.build_receipt_encoded_auto(
                                at_ms,
                                enc_sess.clone(),
                                model_opt,
                                req_id,
                                base_is_auto,
                                counts,
                                failed,
                            ) {
                                rows.push(rec);
                            }
                        }
                    } else if let Some(tokens) = top_tokens.filter(|t| t.total() > 0) {
                        self.grok_pending_responses.clear();
                        self.grok_pending_messages.clear();
                        if let Some(rec) = self.build_receipt_encoded(
                            at_ms,
                            enc_sess,
                            nonempty(&v["model"]).and_then(encode_model),
                            base_req,
                            tokens,
                            failed,
                        ) {
                            rows.push(rec);
                        }
                    } else if kind == "result" && !self.grok_pending_messages.is_empty() {
                        for (msg_id, entry) in std::mem::take(&mut self.grok_pending_messages) {
                            if let Some(rec) = self.build_receipt_encoded(
                                at_ms,
                                entry.session.or_else(|| enc_sess.clone()),
                                entry.model,
                                Some(msg_id),
                                entry.tokens,
                                entry.failed || failed,
                            ) {
                                rows.push(rec);
                            }
                        }
                    }
                }
            }
            Harness::Mcode => {
                if matches!(
                    kind,
                    "exec.started" | "session.started" | "session.resumed" | "turn.started"
                ) {
                    if let Some(sid) = nonempty(&v["sessionId"]).and_then(encode_id) {
                        self.session = sid;
                    }
                    return Ok(rows);
                }
                if kind == "turn.failed" {
                    if let Some(tid) = nonempty(&v["turnId"]).and_then(encode_request_id) {
                        self.mcode_failed_turns.insert(tid);
                    }
                    return Ok(rows);
                }
                let src = if kind == "exec.completed" && v["result"].is_object() {
                    &v["result"]
                } else if matches!(kind, "turn.completed" | "exec.result") {
                    v
                } else {
                    return Ok(rows);
                };
                let u = &src["usage"];
                if !u.is_object() {
                    return Ok(rows);
                }
                let input = n(u, "inputTokens");
                let output = n(u, "outputTokens");
                let reasoning = n(u, "reasoningTokens");
                let cache_read = n(u, "cacheReadTokens");
                let cache_write = n(u, "cacheWriteTokens");
                if reasoning > output {
                    return Err("inconsistent MCode totals");
                }
                if let Some(total) = u["totalTokens"].as_u64() {
                    let sum_io = input.checked_add(output);
                    let sum_all = sum_io
                        .and_then(|s| s.checked_add(cache_read))
                        .and_then(|s| s.checked_add(cache_write));
                    let includes_cache = src["usageTotalIncludesCacheRead"].as_bool();
                    let ok = match includes_cache {
                        Some(true) => Some(total) == sum_all,
                        Some(false) => Some(total) == sum_io,
                        None => Some(total) == sum_all || Some(total) == sum_io,
                    };
                    if !ok {
                        return Err("inconsistent MCode totals");
                    }
                }
                let tokens = TokenCounts {
                    input,
                    output,
                    reasoning,
                    cache_read,
                    cache_write,
                    ..Default::default()
                };
                if tokens.total() == 0 {
                    return Ok(rows);
                }
                let turn_id = nonempty(&src["turnId"]).and_then(encode_request_id);
                if let Some(tid) = &turn_id {
                    if !self.mcode_seen_turns.insert(tid.clone()) {
                        return Ok(rows);
                    }
                }
                let model = nonempty(&src["model"]["modelId"])
                    .or_else(|| nonempty(&src["model"]))
                    .and_then(encode_model);
                let failed = src["status"].as_str().is_some_and(|s| s != "succeeded")
                    || turn_id
                        .as_deref()
                        .is_some_and(|tid| self.mcode_failed_turns.contains(tid));
                if let Some(rec) = self.build_receipt_encoded(
                    at_ms,
                    nonempty(&src["sessionId"]).and_then(encode_id),
                    model,
                    turn_id,
                    tokens,
                    failed,
                ) {
                    rows.push(rec);
                }
            }
            Harness::Kimi => {
                self.decode_kimi(v);
            }
            Harness::Dsh => {
                if v["surfaceOp"]["op"] == "replace" {
                    return Ok(rows);
                }
                if matches!(kind, "session" | "header") {
                    if let Some(id) = nonempty(&v["id"]).and_then(encode_id) {
                        self.session = id;
                    }
                    self.dsh_seeded = v["isSeeded"] == true;
                    self.dsh_seed_remaining =
                        self.dsh_seeded.then(|| v["seedLength"].as_u64()).flatten();
                    return Ok(rows);
                }
                if kind == "session/end-seed" {
                    self.dsh_seeded = false;
                    self.dsh_seed_remaining = None;
                    return Ok(rows);
                }
                if self.dsh_seeded {
                    match self.dsh_seed_remaining {
                        Some(rem) if rem > 0 => {
                            self.dsh_seed_remaining = Some(rem - 1);
                            return Ok(rows);
                        }
                        Some(_) => {
                            self.dsh_seeded = false;
                            self.dsh_seed_remaining = None;
                        }
                        None => return Ok(rows),
                    }
                }
                if v["inherited"] == true || v["data"]["inherited"] == true {
                    return Ok(rows);
                }
                if kind == "assistant/message" {
                    let data = &v["data"];
                    let msg = &data["message"];
                    let u = &data["usage"];
                    if !u.is_object() {
                        return Ok(rows);
                    }
                    let output = n(u, "outputTokens");
                    let reasoning = n(u, "reasoningTokens");
                    if reasoning > output {
                        return Err("inconsistent DSH totals");
                    }
                    let failed = data["isError"] == true
                        || msg["isError"] == true
                        || [data, msg].iter().any(|val| {
                            matches!(val["stopReason"].as_str(), Some("error" | "aborted"))
                        });
                    if let Some(rec) = self.build_receipt(
                        at_ms,
                        None,
                        nonempty(&msg["source"]["model"]).and_then(encode_model),
                        nonempty(&msg["id"]),
                        TokenCounts {
                            input: n(u, "inputTokens"),
                            output,
                            cache_read: n(u, "cacheReadTokens"),
                            cache_write: n(u, "cacheWriteTokens"),
                            reasoning,
                            ..Default::default()
                        },
                        failed,
                    ) {
                        rows.push(rec);
                    }
                }
            }
            _ => {}
        }
        Ok(rows)
    }

    fn decode_kimi(&mut self, v: &Value) {
        let wire_event = if matches!(v["method"].as_str(), Some("event" | "replay"))
            && v["params"]["type"].is_string()
        {
            Some(&v["params"])
        } else if v["type"].is_string() && v["payload"].is_object() {
            Some(v)
        } else {
            None
        };
        if let Some(ev) = wire_event {
            self.decode_kimi_wire_event(ev, None);
            return;
        }

        let kind = v["type"].as_str().unwrap_or_default();
        match kind {
            "config.update" => {
                if let Some(m) = nonempty(&v["model"])
                    .or_else(|| nonempty(&v["modelAlias"]))
                    .and_then(encode_model)
                {
                    let sess = self.session.clone();
                    self.session_models.insert(sess, m.clone());
                    self.init_model = Some(m);
                }
            }
            "turn.ended" => {
                for step in v["steps"]
                    .as_array()
                    .or_else(|| v["modelSteps"].as_array())
                    .into_iter()
                    .flatten()
                {
                    if let (Some(mid), Some(m)) = (
                        nonempty(&step["messageId"]).and_then(encode_request_id),
                        nonempty(&step["model"]).and_then(encode_model),
                    ) {
                        self.kimi_step_models.insert(mid.clone(), m.clone());
                        if let Some(entry) = self.kimi_steps.get_mut(&mid) {
                            entry.model = Some(m);
                        }
                    }
                }
            }
            "context.append_loop_event" => {
                let ev = &v["event"];
                if let Some(tokens) = kimi_camel_usage(&ev["usage"]) {
                    let explicit_key = nonempty(&ev["messageId"])
                        .or_else(|| nonempty(&ev["stepUuid"]))
                        .and_then(encode_request_id);
                    let auto_seq = explicit_key.is_none();
                    let key = explicit_key.unwrap_or_else(|| {
                        self.kimi_anon_seq += 1;
                        format!("._anon:{}", self.kimi_anon_seq)
                    });
                    let model = nonempty(&ev["model"]).and_then(encode_model);
                    let failed = ev["isError"] == true || !ev["error"].is_null();
                    self.upsert_kimi_step(key, auto_seq, model, tokens, failed);
                }
            }
            "agent.message.appended" | "human.agent.message.appended"
                if v["message"]["role"] == "assistant" =>
            {
                let meta = &v["message"]["meta"];
                let meta = if meta.is_object() { meta } else { &v["meta"] };
                if let Some(tokens) = kimi_camel_usage(&meta["usage"]) {
                    let explicit_key = nonempty(&meta["messageId"]).and_then(encode_request_id);
                    let auto_seq = explicit_key.is_none();
                    let key = explicit_key.unwrap_or_else(|| {
                        self.kimi_anon_seq += 1;
                        format!("._anon:{}", self.kimi_anon_seq)
                    });
                    let model = nonempty(&meta["model"]["model"])
                        .or_else(|| nonempty(&meta["model"]))
                        .and_then(encode_model);
                    let failed = meta["isError"] == true || !meta["error"].is_null();
                    self.upsert_kimi_step(key, auto_seq, model, tokens, failed);
                }
            }
            _ => {}
        }
    }

    fn decode_kimi_wire_event(&mut self, ev: &Value, subagent: Option<&str>) {
        let kind = ev["type"].as_str().unwrap_or_default();
        let payload = &ev["payload"];
        match kind {
            "SubagentEvent" if payload["event"].is_object() => {
                let sub = nonempty(&payload["agent_id"])
                    .or_else(|| nonempty(&payload["parent_tool_call_id"]))
                    .unwrap_or("sub");
                self.decode_kimi_wire_event(&payload["event"], Some(sub));
            }
            "StepBegin" => {
                self.kimi_step_interrupted = false;
            }
            "StepInterrupted" => {
                self.kimi_step_interrupted = true;
            }
            "StatusUpdate" => {
                let tu = &payload["token_usage"];
                if !tu.is_object() {
                    return;
                }
                let output = n(tu, "output");
                let tokens = TokenCounts {
                    input: n(tu, "input_other"),
                    output,
                    cache_read: n(tu, "input_cache_read"),
                    cache_write: n(tu, "input_cache_creation"),
                    reasoning: n(tu, "reasoning").min(output),
                    ..Default::default()
                };
                if tokens.total() == 0 {
                    return;
                }
                let explicit_key = match (subagent, nonempty(&payload["message_id"])) {
                    (Some(sub), Some(id)) => encode_request_composite(&[sub, id]),
                    (None, Some(id)) => encode_request_id(id),
                    _ => None,
                };
                let auto_seq = explicit_key.is_none();
                let key = explicit_key.unwrap_or_else(|| {
                    self.kimi_anon_seq += 1;
                    format!("._anon:{}", self.kimi_anon_seq)
                });
                let model = nonempty(&payload["model"]).and_then(encode_model);
                self.upsert_kimi_step(key, auto_seq, model, tokens, self.kimi_step_interrupted);
            }
            _ => {}
        }
    }

    fn upsert_kimi_step(
        &mut self,
        key: String,
        auto_seq: bool,
        model: Option<String>,
        tokens: TokenCounts,
        failed: bool,
    ) {
        let resolved_model = model.or_else(|| self.kimi_step_models.get(&key).cloned());
        match self.kimi_steps.get_mut(&key) {
            Some(existing) => {
                existing.tokens = tokens;
                if resolved_model.is_some() {
                    existing.model = resolved_model;
                }
                existing.failed |= failed;
            }
            None => {
                self.kimi_steps.insert(
                    key,
                    PendingEntry {
                        session: None,
                        model: resolved_model,
                        tokens,
                        failed,
                        auto_seq,
                    },
                );
            }
        }
    }
}

fn kimi_camel_usage(u: &Value) -> Option<TokenCounts> {
    if !u.is_object() {
        return None;
    }
    let output = n(u, "output");
    let tokens = TokenCounts {
        input: n(u, "inputOther"),
        output,
        cache_read: n(u, "inputCacheRead"),
        cache_write: n(u, "inputCacheCreation"),
        reasoning: n(u, "reasoning").min(output),
        ..Default::default()
    };
    (tokens.total() > 0).then_some(tokens)
}
