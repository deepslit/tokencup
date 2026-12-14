import { Check, Copy, TerminalSquare } from "lucide-react";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { Card, CardHeader } from "@/components/ui/Card";
import { Segmented } from "@/components/ui/Segmented";

/** Setup snippets for the `tokencup status` CLI (mirrors crates/cli/README.md). */
const SNIPPETS = {
  claude: {
    file: "~/.claude/settings.json",
    code: `{
  "statusLine": { "type": "command", "command": "tokencup status" }
}`,
  },
  powershell: {
    file: "$PROFILE",
    code: `function prompt {
    $usage = tokencup status --cwd $PWD.Path --no-color
    if ($usage) { Write-Host "$usage " -NoNewline }
    "PS $($PWD.Path)> "
}`,
  },
  tmux: { file: "~/.tmux.conf", code: `set -g status-right '#(tokencup status --no-color)'` },
  zsh: {
    file: "~/.zshrc",
    code: `setopt PROMPT_SUBST
tokencup_prompt() {
  local usage
  usage=$(tokencup status --cwd "$PWD" --no-color)
  print -rn -- "\${usage//\%/%%}"
}
PROMPT='$(tokencup_prompt) %~ %# '`,
  },
} as const;
type Shell = keyof typeof SNIPPETS;

export function StatuslineSettings({ index }: { index: number }) {
  const { t } = useTranslation();
  const [shell, setShell] = useState<Shell>("claude");
  const s = SNIPPETS[shell];
  return (
    <Card index={index} id="statusline">
      <CardHeader title={t("settings.statusline.title")} extra={<TerminalSquare size={16} className="text-ink-3" />} />
      <p className="-mt-1 mb-3 text-[12px] leading-relaxed text-ink-3">{t("settings.statusline.desc")}</p>
      <div className="sunken mb-3 rounded-[16px] px-3.5 py-2.5 font-mono text-[11.5px] text-ink-2">
        <span className="text-ink">$12.40</span> today · 5h <span className="text-warn">63%</span> ↻1h12m · 7d <span className="text-good">41%</span> · 182 tok/s
      </div>
      <Snippet label={t("settings.statusline.install")} code={"cargo install --path crates/cli\ntokencup status"} />
      <div className="mt-3 mb-2 flex items-center justify-between gap-2">
        <Segmented<Shell>
          size="sm"
          value={shell}
          onChange={setShell}
          options={[
            { value: "claude", label: "Claude Code" },
            { value: "powershell", label: "PowerShell" },
            { value: "tmux", label: "tmux" },
            { value: "zsh", label: "zsh" },
          ]}
        />
      </div>
      <Snippet label={s.file} code={s.code} />
    </Card>
  );
}

function Snippet({ label, code }: { label: string; code: string }) {
  const { t } = useTranslation();
  const [copied, setCopied] = useState(false);
  const copy = async () => {
    try {
      await navigator.clipboard.writeText(code);
      setCopied(true);
      setTimeout(() => setCopied(false), 1400);
    } catch {
      /* clipboard unavailable */
    }
  };
  return (
    <div className="overflow-hidden rounded-[16px] bg-[#16181d] text-[#e8e6e1] ring-1 ring-white/[0.06]">
      <div className="flex items-center justify-between px-3.5 pt-2">
        <span className="font-mono text-[10.5px] text-white/40">{label}</span>
        <button type="button" onClick={copy} className="inline-flex h-6 items-center gap-1 rounded-full px-2 text-[11px] text-white/60 hover:bg-white/10 hover:text-white">
          {copied ? <Check size={11} /> : <Copy size={11} />} {copied ? t("settings.statusline.copied") : t("settings.statusline.copy")}
        </button>
      </div>
      <pre className="overflow-x-auto px-3.5 pt-1 pb-3 font-mono text-[11.5px] leading-relaxed select-text no-scrollbar">{code}</pre>
    </div>
  );
}
