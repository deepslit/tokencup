// A fake model server for the harness end-to-end tests. It speaks just enough of the
// Anthropic Messages, OpenAI Chat Completions, OpenAI Responses and Gemini APIs for a
// coding CLI to finish a turn, and answers every request with a short fixed reply and
// known, distinctive token usage.
//
// Response n (1-based, counted across all APIs) reports, in Tokencup's disjoint buckets:
//   input (fresh)   n*10000 + 1111
//   cache read      n*10000 + 2222
//   cache write 5m  n*10000 + 3333   (Anthropic only)
//   cache write 1h  n*10000 + 4444   (Anthropic only)
//   output          n*100 + 55       (includes reasoning)
//   reasoning       7                (OpenAI and Gemini only)
// Each API reports them in its own shape (OpenAI and Gemini count cached tokens inside
// the prompt total, Gemini counts thoughts outside the candidates). Every response is
// appended to a JSONL ledger with the numbers Tokencup should read for it.
//
// No credentials are checked or stored: any key is accepted and never logged.

import http from "node:http";
import fs from "node:fs";
import crypto from "node:crypto";

export const REPLY = "E2E-OK";

export function usageFor(n, api) {
  const base = n * 10000;
  const expect = {
    input: base + 1111,
    output: n * 100 + 55,
    cacheRead: base + 2222,
    cacheWrite: api === "anthropic" ? base + 3333 : 0,
    cacheWrite1h: api === "anthropic" ? base + 4444 : 0,
    reasoning: api === "anthropic" ? 0 : 7,
  };
  return expect;
}

function anthropicUsage(e) {
  return {
    input_tokens: e.input,
    cache_creation_input_tokens: e.cacheWrite + e.cacheWrite1h,
    cache_read_input_tokens: e.cacheRead,
    cache_creation: {
      ephemeral_5m_input_tokens: e.cacheWrite,
      ephemeral_1h_input_tokens: e.cacheWrite1h,
    },
    output_tokens: e.output,
    service_tier: "standard",
  };
}

function chatUsage(e) {
  return {
    prompt_tokens: e.input + e.cacheRead,
    completion_tokens: e.output,
    total_tokens: e.input + e.cacheRead + e.output,
    prompt_tokens_details: { cached_tokens: e.cacheRead },
    completion_tokens_details: { reasoning_tokens: e.reasoning },
  };
}

function responsesUsage(e) {
  return {
    input_tokens: e.input + e.cacheRead,
    input_tokens_details: { cached_tokens: e.cacheRead },
    output_tokens: e.output,
    output_tokens_details: { reasoning_tokens: e.reasoning },
    total_tokens: e.input + e.cacheRead + e.output,
  };
}

function geminiUsage(e) {
  return {
    promptTokenCount: e.input + e.cacheRead,
    cachedContentTokenCount: e.cacheRead,
    candidatesTokenCount: e.output - e.reasoning,
    thoughtsTokenCount: e.reasoning,
    totalTokenCount: e.input + e.cacheRead + e.output,
  };
}

// A main agent turn sends the harness's tool set. Helper calls (titles, routers,
// summaries) send none or a single structured-output tool.
const isMain = (body) => Array.isArray(body.tools) && body.tools.length > 1;

const id = (prefix) => `${prefix}${crypto.randomBytes(9).toString("hex")}`;

function sse(res) {
  res.writeHead(200, {
    "content-type": "text/event-stream",
    "cache-control": "no-cache",
    connection: "keep-alive",
  });
  return {
    event(name, data) {
      res.write(`event: ${name}\ndata: ${JSON.stringify(data)}\n\n`);
    },
    data(data) {
      res.write(`data: ${typeof data === "string" ? data : JSON.stringify(data)}\n\n`);
    },
    end() {
      res.end();
    },
  };
}

function json(res, status, body) {
  res.writeHead(status, { "content-type": "application/json" });
  res.end(JSON.stringify(body));
}

// A request that asks for structured JSON gets a JSON object that satisfies the helper
// prompts we know of (model routers, next-speaker checks), so the harness moves on.
const JSON_REPLY = JSON.stringify({
  reasoning: "e2e",
  model_choice: "flash",
  next_speaker: "user",
  title: "E2E",
});

export function createServer({ ledger, models = ["e2e-fake-model"], log = () => {} } = {}) {
  let n = 0;
  const record = (entry) => {
    if (ledger) fs.appendFileSync(ledger, JSON.stringify(entry) + "\n");
  };
  // The response is in the ledger once it was fully written. A client that hung up
  // first (an aborted helper call) gets an "aborted" entry instead, since it never
  // saw the usage.
  let current = null;
  const respond = (api, path, model, body, main) => {
    n += 1;
    const expect = usageFor(n, api);
    const tools = Array.isArray(body?.tools) ? body.tools.length : 0;
    const entry = { kind: "response", n, api, path, model, main, tools, stream: !!body?.stream, expect };
    const res = current;
    if (!res) {
      record(entry);
    } else {
      res.on("finish", () => record(entry));
      res.on("close", () => {
        if (!res.writableFinished) record({ ...entry, kind: "aborted" });
      });
    }
    return { n, expect };
  };

  const anthropic = (req, res, body, path) => {
    const model = body.model || "unknown";
    const main = isMain(body);
    const { expect } = respond("anthropic", path, model, body, main);
    const msgId = id("msg_e2e_");
    const usage = anthropicUsage(expect);
    if (!body.stream) {
      return json(res, 200, {
        id: msgId,
        type: "message",
        role: "assistant",
        model,
        content: [{ type: "text", text: REPLY }],
        stop_reason: "end_turn",
        stop_sequence: null,
        usage,
      });
    }
    const s = sse(res);
    s.event("message_start", {
      type: "message_start",
      message: {
        id: msgId,
        type: "message",
        role: "assistant",
        model,
        content: [],
        stop_reason: null,
        stop_sequence: null,
        usage: { ...usage, output_tokens: 1 },
      },
    });
    s.event("content_block_start", {
      type: "content_block_start",
      index: 0,
      content_block: { type: "text", text: "" },
    });
    s.event("ping", { type: "ping" });
    s.event("content_block_delta", {
      type: "content_block_delta",
      index: 0,
      delta: { type: "text_delta", text: REPLY },
    });
    s.event("content_block_stop", { type: "content_block_stop", index: 0 });
    s.event("message_delta", {
      type: "message_delta",
      delta: { stop_reason: "end_turn", stop_sequence: null },
      usage: {
        input_tokens: usage.input_tokens,
        cache_creation_input_tokens: usage.cache_creation_input_tokens,
        cache_read_input_tokens: usage.cache_read_input_tokens,
        output_tokens: usage.output_tokens,
      },
    });
    s.event("message_stop", { type: "message_stop" });
    s.end();
  };

  const chat = (req, res, body, path) => {
    const model = body.model || "unknown";
    const main = isMain(body);
    const { expect } = respond("chat", path, model, body, main);
    const chatId = id("chatcmpl-e2e");
    const created = Math.floor(Date.now() / 1000);
    const usage = chatUsage(expect);
    const wantsJson = body.response_format && body.response_format.type !== "text";
    const content = wantsJson ? JSON_REPLY : REPLY;
    if (!body.stream) {
      return json(res, 200, {
        id: chatId,
        object: "chat.completion",
        created,
        model,
        choices: [
          {
            index: 0,
            message: { role: "assistant", content },
            finish_reason: "stop",
            logprobs: null,
          },
        ],
        usage,
      });
    }
    const includeUsage = !!body.stream_options?.include_usage;
    const chunk = (choices, extra = {}) => ({
      id: chatId,
      object: "chat.completion.chunk",
      created,
      model,
      choices,
      ...extra,
    });
    const s = sse(res);
    s.data(chunk([{ index: 0, delta: { role: "assistant", content: "" }, finish_reason: null }]));
    s.data(chunk([{ index: 0, delta: { content }, finish_reason: null }]));
    if (includeUsage) {
      s.data(chunk([{ index: 0, delta: {}, finish_reason: "stop" }]));
      s.data(chunk([], { usage }));
    } else {
      // Providers such as Moonshot and DeepSeek attach usage to the last choice chunk.
      s.data(chunk([{ index: 0, delta: {}, finish_reason: "stop", usage }], { usage }));
    }
    s.data("[DONE]");
    s.end();
  };

  const responses = (req, res, body, path) => {
    const model = body.model || "unknown";
    const main = isMain(body);
    const { expect } = respond("responses", path, model, body, main);
    const respId = id("resp_e2e_");
    const itemId = id("msg_e2e_");
    const created = Math.floor(Date.now() / 1000);
    const text = body.text?.format && body.text.format.type !== "text" ? JSON_REPLY : REPLY;
    const item = {
      id: itemId,
      type: "message",
      status: "completed",
      role: "assistant",
      content: [{ type: "output_text", text, annotations: [] }],
    };
    const base = {
      id: respId,
      object: "response",
      created_at: created,
      model,
      parallel_tool_calls: true,
      tool_choice: "auto",
      tools: [],
    };
    const completed = {
      ...base,
      status: "completed",
      output: [item],
      usage: responsesUsage(expect),
    };
    if (!body.stream) return json(res, 200, completed);
    const s = sse(res);
    let seq = 0;
    const ev = (type, data) => s.event(type, { type, sequence_number: seq++, ...data });
    ev("response.created", { response: { ...base, status: "in_progress", output: [] } });
    ev("response.in_progress", { response: { ...base, status: "in_progress", output: [] } });
    ev("response.output_item.added", {
      output_index: 0,
      item: { ...item, status: "in_progress", content: [] },
    });
    ev("response.content_part.added", {
      item_id: itemId,
      output_index: 0,
      content_index: 0,
      part: { type: "output_text", text: "", annotations: [] },
    });
    ev("response.output_text.delta", {
      item_id: itemId,
      output_index: 0,
      content_index: 0,
      delta: text,
    });
    ev("response.output_text.done", { item_id: itemId, output_index: 0, content_index: 0, text });
    ev("response.content_part.done", {
      item_id: itemId,
      output_index: 0,
      content_index: 0,
      part: item.content[0],
    });
    ev("response.output_item.done", { output_index: 0, item });
    ev("response.completed", { response: completed });
    s.end();
  };

  const gemini = (req, res, body, path, model, method, alt) => {
    if (method === "countTokens") return json(res, 200, { totalTokens: 42 });
    const main = isMain(body);
    const { expect } = respond("gemini", path, model, { ...body, stream: method !== "generateContent" }, main);
    const mime = body.generationConfig?.responseMimeType || body.generation_config?.response_mime_type;
    const text = mime === "application/json" ? JSON_REPLY : REPLY;
    const payload = {
      candidates: [
        {
          content: { role: "model", parts: [{ text }] },
          finishReason: "STOP",
          index: 0,
        },
      ],
      usageMetadata: geminiUsage(expect),
      modelVersion: model,
      responseId: id("e2e-"),
    };
    if (method === "generateContent") return json(res, 200, payload);
    if (alt === "sse") {
      const s = sse(res);
      s.data(payload);
      return s.end();
    }
    return json(res, 200, [payload]);
  };

  const listModels = (req, res) => {
    if (req.headers["anthropic-version"]) {
      const data = models.map((m) => ({
        type: "model",
        id: m,
        display_name: m,
        created_at: "2026-01-01T00:00:00Z",
      }));
      return json(res, 200, { data, has_more: false, first_id: models[0], last_id: models.at(-1) });
    }
    if (req.headers["x-goog-api-key"]) {
      return json(res, 200, {
        models: models.map((m) => ({
          name: `models/${m}`,
          displayName: m,
          supportedGenerationMethods: ["generateContent", "countTokens"],
          inputTokenLimit: 1000000,
          outputTokenLimit: 65536,
        })),
      });
    }
    return json(res, 200, {
      object: "list",
      data: models.map((m) => ({
        id: m,
        object: "model",
        created: 1767225600,
        owned_by: "e2e",
        context_window: 200000,
        context_length: 200000,
        max_tokens: 32000,
      })),
    });
  };

  const server = http.createServer((req, res) => {
    const url = new URL(req.url, "http://127.0.0.1");
    const path = url.pathname;
    let raw = "";
    req.setEncoding("utf8");
    req.on("data", (c) => (raw += c));
    req.on("end", () => {
      let body = {};
      if (raw) {
        try {
          body = JSON.parse(raw);
        } catch {
          body = {};
        }
      }
      current = res;
      const tools = Array.isArray(body.tools) ? body.tools.length : 0;
      record({ kind: "request", method: req.method, path, model: body.model, stream: !!body.stream, tools });
      log(`${req.method} ${path}${body.model ? ` model=${body.model}` : ""} tools=${tools}`);
      try {
        const gem = path.match(/\/models\/([^/:]+):(generateContent|streamGenerateContent|countTokens)$/);
        if (req.method === "POST" && gem) {
          return gemini(req, res, body, path, decodeURIComponent(gem[1]), gem[2], url.searchParams.get("alt"));
        }
        if (req.method === "POST" && path.endsWith("/messages/count_tokens")) {
          return json(res, 200, { input_tokens: 42 });
        }
        if (req.method === "POST" && path.endsWith("/messages")) return anthropic(req, res, body, path);
        if (req.method === "POST" && path.endsWith("/chat/completions")) return chat(req, res, body, path);
        if (req.method === "POST" && path.endsWith("/responses")) return responses(req, res, body, path);
        if (req.method === "GET" && /\/models\/?$/.test(path)) return listModels(req, res);
        if (req.method === "GET" && /\/models\/[^/]+$/.test(path)) {
          const m = decodeURIComponent(path.split("/").at(-1));
          return json(res, 200, { id: m, object: "model", created: 1767225600, owned_by: "e2e" });
        }
        if (req.method === "HEAD" || (req.method === "GET" && (path === "/" || path.endsWith("/health")))) {
          res.writeHead(200);
          return res.end();
        }
        json(res, 404, { error: { type: "not_found", message: `fake server: no route for ${req.method} ${path}` } });
      } catch (err) {
        json(res, 500, { error: { type: "server_error", message: String(err) } });
      }
    });
  });
  return server;
}

export function start(options = {}) {
  const server = createServer(options);
  return new Promise((resolve) => {
    server.listen(options.port ?? 0, "127.0.0.1", () => resolve(server));
  });
}

// Standalone: node fake-server.mjs [--port N] [--ledger FILE]
if (import.meta.url === `file://${process.argv[1]}` || process.argv[1]?.endsWith("fake-server.mjs")) {
  const args = process.argv.slice(2);
  const opt = (name) => {
    const i = args.indexOf(name);
    return i >= 0 ? args[i + 1] : undefined;
  };
  const server = await start({
    port: Number(opt("--port") ?? 0),
    ledger: opt("--ledger"),
    models: (opt("--models") ?? "e2e-fake-model").split(","),
    log: (line) => console.log(line),
  });
  console.log(`fake model server listening on http://127.0.0.1:${server.address().port}`);
}
