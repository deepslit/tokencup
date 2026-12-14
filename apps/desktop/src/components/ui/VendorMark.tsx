import { HarnessLogo, MonoLetter } from "@/components/ui/HarnessLogo";
import { vendorMeta } from "@/lib/accounts";

/**
 * The platform's own mark (Lobe Icons, MIT — assets/vendor/README.md) instead of a harness logo or a letter.
 * OpenAI is the OpenAI knot (not the Codex app), Google the G, MiMo Xiaomi's stacked wordmark in a black tile (like its favicon). Mono marks take
 * `--logo-ink`. Bundled eagerly as strings (≈18 KB raw for all of them): no fetch, no empty first frame.
 */
const LOBE = import.meta.glob<string>(
  "../../assets/vendor/{openai,google-color,zhipu-color,minimax-color,volcengine-color,openrouter,stepfun-color,siliconflow-color,ollama,deepseek-color,xai,mimo-color}.svg",
  { query: "?raw", import: "default", eager: true },
);
const LOBE_KEY: Record<string, string> = {
  openai: "openai",
  google: "google-color",
  zhipu: "zhipu-color",
  minimax: "minimax-color",
  volcengine: "volcengine-color",
  openrouter: "openrouter",
  stepfun: "stepfun-color",
  siliconflow: "siliconflow-color",
  ollama: "ollama",
  deepseek: "deepseek-color",
  xai: "xai",
  mimo: "mimo-color",
};

function LobeMark({ svg, name, size }: { svg: string; name: string; size: number }) {
  return (
    <span role="img" aria-label={name} title={name} className="ccp-mark inline-grid shrink-0 place-items-center" style={{ width: size, height: size }}>
      <span
        aria-hidden
        className="ccp-mark-svg block text-[var(--logo-ink)]"
        style={{ width: size * 0.9, height: size * 0.9 }}
        dangerouslySetInnerHTML={{ __html: svg }}
      />
    </span>
  );
}

/** Very dark brand colours (Ollama #222) would vanish in the dark theme: those letters use the logo ink. */
function readable(hex: string): string {
  const m = /^#([0-9a-f]{3}|[0-9a-f]{6})$/i.exec(hex);
  if (!m) return hex;
  const v = m[1].length === 3 ? [...m[1]].map((c) => c + c).join("") : m[1];
  const [r, g, b] = [0, 2, 4].map((i) => parseInt(v.slice(i, i + 2), 16) / 255);
  return 0.2126 * r + 0.7152 * g + 0.0722 * b < 0.2 ? "var(--logo-ink)" : hex;
}

/** Platform mark: its own mark when vendored (LOBE_KEY), else the harness logo (Anthropic → Claude), else its letter in the brand colour. */
export function VendorMark({ vendor, size = 20 }: { vendor: string; size?: number }) {
  const m = vendorMeta(vendor);
  const svg = LOBE_KEY[vendor] && LOBE[`../../assets/vendor/${LOBE_KEY[vendor]}.svg`];
  if (svg) return <LobeMark svg={svg} name={m.name} size={size} />;
  if (m.logo) return <HarnessLogo harness={m.logo} size={size} title={m.name} />;
  return (
    <span role="img" aria-label={m.name} title={m.name} className="ccp-mark inline-grid shrink-0 place-items-center" style={{ width: size, height: size }}>
      <MonoLetter text={[...m.name][0]} tint={readable(m.color)} size={size} />
    </span>
  );
}
