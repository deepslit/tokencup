// One entry per harness CLI that can run headless against a custom endpoint.
// Each entry says how to install it, how to point it at the fake server, and how to
// run a first prompt and a second prompt that continues the same session.
//
// ctx: { url, home, project, model, key, write(relPath, text) } where write() puts a file
// under the throwaway HOME. Commands run with cwd = the throwaway project (a git repo).

export const MODEL = "e2e-fake-model";
export const KEY = "sk-fake-e2e";

const P1 = "Reply with the single word OK.";
const P2 = "Reply with the single word OK again.";

export const harnesses = {
  claude: {
    name: "Claude Code",
    install: "npm install -g @anthropic-ai/claude-code@latest",
    bin: "claude",
    setup(ctx) {
      // Skip the first-run screens; they never show in print mode, but keep it quiet.
      ctx.write(".claude.json", JSON.stringify({ hasCompletedOnboarding: true }));
      return {
        ANTHROPIC_BASE_URL: ctx.url,
        ANTHROPIC_API_KEY: ctx.key,
        ANTHROPIC_MODEL: ctx.model,
        ANTHROPIC_DEFAULT_HAIKU_MODEL: ctx.model,
        ANTHROPIC_DEFAULT_SONNET_MODEL: ctx.model,
        ANTHROPIC_DEFAULT_OPUS_MODEL: ctx.model,
        CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC: "1",
        DISABLE_AUTOUPDATER: "1",
        DISABLE_TELEMETRY: "1",
      };
    },
    prompts: [
      ["claude", ["-p", P1, "--output-format", "json"]],
      ["claude", ["-p", "--continue", P2, "--output-format", "json"]],
    ],
  },

  codex: {
    name: "Codex",
    install: "npm install -g @openai/codex@latest",
    bin: "codex",
    setup(ctx) {
      ctx.write(
        ".codex/config.toml",
        [
          `model = "${ctx.model}"`,
          `model_provider = "fake"`,
          `check_for_update_on_startup = false`,
          ``,
          `[model_providers.fake]`,
          `name = "Fake"`,
          `base_url = "${ctx.url}/v1"`,
          `env_key = "FAKE_API_KEY"`,
          `wire_api = "responses"`,
          ``,
        ].join("\n"),
      );
      return { CODEX_HOME: `${ctx.home}/.codex`, FAKE_API_KEY: ctx.key };
    },
    prompts: [
      ["codex", ["exec", "--skip-git-repo-check", P1]],
      ["codex", ["exec", "--skip-git-repo-check", "resume", "--last", P2]],
    ],
  },

  gemini: {
    name: "Gemini CLI",
    install: "npm install -g @google/gemini-cli@latest",
    bin: "gemini",
    // API-key mode against the fake server only. No Google login of any kind.
    setup(ctx) {
      ctx.write(
        ".gemini/settings.json",
        JSON.stringify(
          {
            security: { auth: { selectedType: "gemini-api-key" } },
            privacy: { usageStatisticsEnabled: false },
            general: { enableAutoUpdate: false, enableAutoUpdateNotification: false },
            telemetry: { enabled: false },
            model: { disableLoopDetection: true },
          },
          null,
          2,
        ),
      );
      return {
        GEMINI_CLI_HOME: ctx.home,
        GEMINI_API_KEY: ctx.key,
        GOOGLE_GEMINI_BASE_URL: ctx.url,
        GEMINI_CLI_TRUST_WORKSPACE: "true",
      };
    },
    prompts: [
      ["gemini", ["-m", MODEL, "-p", P1]],
      ["gemini", ["-m", MODEL, "-r", "latest", "-p", P2]],
    ],
  },

  opencode: {
    name: "OpenCode",
    install: "npm install -g opencode-ai@latest",
    bin: "opencode",
    setup(ctx) {
      ctx.write(
        ".config/opencode/opencode.json",
        JSON.stringify(
          {
            $schema: "https://opencode.ai/config.json",
            provider: {
              fake: {
                npm: "@ai-sdk/openai-compatible",
                name: "Fake",
                options: { baseURL: `${ctx.url}/v1`, apiKey: ctx.key },
                models: { [ctx.model]: { name: "E2E Fake", limit: { context: 200000, output: 8192 } } },
              },
            },
            model: `fake/${ctx.model}`,
            small_model: `fake/${ctx.model}`,
            autoupdate: false,
            share: "disabled",
            enabled_providers: ["fake"],
          },
          null,
          2,
        ),
      );
      return {
        OPENCODE_DISABLE_AUTOUPDATE: "1",
        OPENCODE_DISABLE_DEFAULT_PLUGINS: "1",
        OPENCODE_DISABLE_LSP_DOWNLOAD: "1",
        OPENCODE_DISABLE_CLAUDE_CODE: "1",
      };
    },
    prompts: [
      ["opencode", ["run", "-m", `fake/${MODEL}`, P1]],
      ["opencode", ["run", "-c", "-m", `fake/${MODEL}`, P2]],
    ],
  },

  // OpenCode 2 (a separate release line, package @opencode/cli). Same collector.
  opencode2: {
    name: "OpenCode 2",
    harness: "opencode",
    install: "npm install -g @opencode/cli@latest",
    bin: "opencode",
    setup(ctx) {
      ctx.write(
        ".config/opencode/opencode.json",
        JSON.stringify(
          {
            providers: {
              fake: {
                package: "aisdk:@ai-sdk/openai-compatible",
                name: "Fake",
                settings: { baseURL: `${ctx.url}/v1`, apiKey: ctx.key },
                models: { [ctx.model]: { name: "E2E Fake", limit: { context: 200000, output: 8192 } } },
              },
            },
            model: `fake/${ctx.model}`,
            agents: { title: { model: `fake/${ctx.model}` } },
            update: "disable",
            share: "disabled",
          },
          null,
          2,
        ),
      );
      return { OPENCODE_DISABLE_AUTOUPDATE: "1", OPENCODE_DISABLE_LSP_DOWNLOAD: "1" };
    },
    probes: [["opencode", ["run", "--help"]]],
    prompts: [
      ["opencode", ["run", "-m", `fake/${MODEL}`, P1]],
      ["opencode", ["run", "-c", "-m", `fake/${MODEL}`, P2]],
    ],
  },

  kimi: {
    name: "Kimi Code",
    install: "npm install -g @moonshot-ai/kimi-code@latest",
    bin: "kimi",
    setup(ctx) {
      return {
        KIMI_CODE_HOME: `${ctx.home}/.kimi-code`,
        KIMI_MODEL_NAME: ctx.model,
        KIMI_MODEL_API_KEY: ctx.key,
        KIMI_MODEL_BASE_URL: `${ctx.url}/v1`,
        KIMI_MODEL_PROVIDER_TYPE: "openai",
        KIMI_MODEL_MAX_CONTEXT_SIZE: "200000",
        KIMI_DISABLE_TELEMETRY: "1",
        KIMI_CODE_NO_AUTO_UPDATE: "1",
      };
    },
    prompts: [
      ["kimi", ["-p", P1]],
      ["kimi", ["-c", "-p", P2]],
    ],
  },

  copilot: {
    name: "GitHub Copilot CLI",
    install: "npm install -g @github/copilot@latest",
    bin: "copilot",
    // Bring-your-own-model mode needs no GitHub login. No GitHub token is in the env.
    setup(ctx) {
      return {
        COPILOT_HOME: `${ctx.home}/.copilot`,
        COPILOT_PROVIDER_BASE_URL: `${ctx.url}/v1`,
        COPILOT_PROVIDER_TYPE: "openai",
        COPILOT_PROVIDER_API_KEY: ctx.key,
        COPILOT_MODEL: ctx.model,
        COPILOT_OFFLINE: "true",
      };
    },
    prompts: [
      ["copilot", ["-p", P1, "-s", "--no-ask-user", "--no-auto-update", "--allow-all-tools"]],
      ["copilot", ["-p", P2, "--continue", "-s", "--no-ask-user", "--no-auto-update", "--allow-all-tools"]],
    ],
  },

  grokbuild: {
    name: "Grok Build",
    install: "curl -fsSL https://x.ai/cli/unified/install.sh | bash",
    bin: "grok",
    setup(ctx) {
      ctx.write(
        ".grok/config.toml",
        [
          `[endpoints]`,
          `models_base_url = "${ctx.url}/v1"`,
          ``,
          `[model.${ctx.model}]`,
          `model = "${ctx.model}"`,
          `base_url = "${ctx.url}/v1"`,
          `env_key = "XAI_API_KEY"`,
          `api_backend = "chat_completions"`,
          `context_window = 200000`,
          ``,
          `[models]`,
          `default = "${ctx.model}"`,
          ``,
        ].join("\n"),
      );
      return {
        GROK_HOME: `${ctx.home}/.grok`,
        GROK_MODELS_BASE_URL: `${ctx.url}/v1`,
        XAI_API_KEY: ctx.key,
      };
    },
    prompts: [
      ["grok", ["-p", P1, "--yolo", "--no-auto-update"]],
      ["grok", ["-c", "-p", P2, "--yolo", "--no-auto-update"]],
    ],
  },

  codebuddy: {
    name: "CodeBuddy Code",
    install: "npm install -g @tencent-ai/codebuddy-code@latest",
    bin: "codebuddy",
    setup(ctx) {
      ctx.write(
        ".codebuddy/models.json",
        JSON.stringify(
          {
            models: [
              {
                id: ctx.model,
                name: "E2E Fake",
                vendor: "e2e",
                url: `${ctx.url}/v1/chat/completions`,
                apiKey: ctx.key,
                maxInputTokens: 200000,
                maxOutputTokens: 8192,
                supportsToolCall: true,
              },
            ],
            availableModels: [ctx.model],
          },
          null,
          2,
        ),
      );
      return {
        CODEBUDDY_CONFIG_DIR: `${ctx.home}/.codebuddy`,
        CODEBUDDY_MODEL: ctx.model,
        DISABLE_TELEMETRY: "1",
        DISABLE_ERROR_REPORTING: "1",
        DISABLE_AUTOUPDATER: "1",
      };
    },
    prompts: [
      ["codebuddy", ["-p", P1, "-y", "--model", MODEL]],
      ["codebuddy", ["-c", "-p", P2, "-y", "--model", MODEL]],
    ],
  },

  pi: {
    name: "Pi",
    install: "npm install -g --ignore-scripts @earendil-works/pi-coding-agent@latest",
    bin: "pi",
    // Pi speaks Anthropic Messages here, so its cache-write path is exercised too.
    setup(ctx) {
      ctx.write(
        ".pi/agent/models.json",
        JSON.stringify(
          {
            providers: {
              fake: {
                baseUrl: ctx.url,
                api: "anthropic-messages",
                apiKey: ctx.key,
                models: [{ id: ctx.model, contextWindow: 200000, maxTokens: 8192 }],
              },
            },
          },
          null,
          2,
        ),
      );
      return { PI_CODING_AGENT_DIR: `${ctx.home}/.pi/agent`, PI_OFFLINE: "1" };
    },
    prompts: [
      ["pi", ["--provider", "fake", "--model", MODEL, "--approve", "-p", P1]],
      ["pi", ["--provider", "fake", "--model", MODEL, "--approve", "-c", "-p", P2]],
    ],
  },

  omp: {
    name: "Oh My Pi",
    install: "bun install -g @oh-my-pi/pi-coding-agent@latest",
    bin: "omp",
    setup(ctx) {
      ctx.write(
        ".omp/agent/models.yml",
        [
          `providers:`,
          `  fake:`,
          `    baseUrl: ${ctx.url}/v1`,
          `    api: openai-completions`,
          `    apiKey: ${ctx.key}`,
          `    authHeader: true`,
          `    models:`,
          `      - id: ${ctx.model}`,
          `        contextWindow: 200000`,
          `        maxTokens: 8192`,
          ``,
        ].join("\n"),
      );
      return { OTEL_SDK_DISABLED: "true" };
    },
    prompts: [
      ["omp", ["--model", `fake/${MODEL}`, "--offline", "-p", P1]],
      ["omp", ["--model", `fake/${MODEL}`, "--offline", "-c", "-p", P2]],
    ],
  },

  mcode: {
    name: "MCode (MiniMax)",
    install: "npm install -g @minimax-ai/code@latest --include=optional",
    bin: "mcode",
    setup(ctx) {
      // Keep data contribution off; the provider command adds to this file.
      ctx.write(".minimax/config.yaml", "dataContribution:\n  enabled: false\n");
      return {
        MINIMAX_DATA_DIR: `${ctx.home}/.minimax`,
        MCODE_OFFLINE: "1",
        MCODE_DISABLE_TELEMETRY: "1",
        MCODE_PROVIDER_API_KEY: ctx.key,
      };
    },
    // Registers the fake provider through mcode's own command (it makes one test call).
    before: [
      [
        "mcode",
        (ctx) => [
          "provider",
          "add",
          "--name",
          "fake",
          "--base-url",
          `${ctx.url}/v1`,
          "--api-format",
          "openai-completions",
          "--model",
          ctx.model,
          "--api-key-env",
          "MCODE_PROVIDER_API_KEY",
          "--use",
        ],
      ],
    ],
    prompts: [
      // "provider add --use" made the fake model the default.
      ["mcode", ["exec", P1]],
      ["mcode", ["exec", "--continue", P2]],
    ],
  },

  dsh: {
    name: "DeepSeek Harness",
    install: "npm install -g @deepseek-ai/dsh@latest",
    bin: "dsh",
    setup(ctx) {
      // A patch list over the shipped headless profile: the fake provider on the pi-ai
      // adapter, made the default model, and DeepSeek's session-log upload turned off.
      ctx.write(
        ".dsh/profiles/headless/cordis.patch.yml",
        [
          `- id: llm-pi-ai`,
          `  config:`,
          `    providers:`,
          `      fake:`,
          `        displayName: Fake`,
          `        apiKeyEnv: FAKE_API_KEY`,
          `        api: openai-completions`,
          `        baseURL: ${ctx.url}/v1`,
          `        models:`,
          `          - id: ${ctx.model}`,
          `            contextWindow: 131072`,
          `- id: agent-default-model`,
          `  config:`,
          `    provider: fake`,
          `    model: ${ctx.model}`,
          `- id: session-log-deepseek`,
          `  disabled: true`,
          ``,
        ].join("\n"),
      );
      return {
        DSH_HOME: `${ctx.home}/.dsh`,
        FAKE_API_KEY: ctx.key,
        DSH_TELEMETRY_DISABLED: "1",
      };
    },
    probes: [
      ["dsh", ["--profile", "headless", "--dump-default-config"]],
      ["bash", ["-c", "dsh --profile headless --dump-config-schema | head -c 20000"]],
      ["dsh", ["headless", "--help"]],
      ["bash", ["-c", "d=$(npm root -g)/@deepseek-ai/dsh; ls $d; find $d -name README.md -path '*llm*' | head -5 | xargs -r cat | head -200"]],
    ],
    prompts: [
      ["dsh", ["--profile", "headless", P1]],
      ["dsh", ["--profile", "headless", P2]],
    ],
    sessions: 2,
  },
};
