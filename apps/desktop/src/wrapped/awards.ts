import {
  MoonStar,
  ScrollText,
  Orbit,
  Heart,
  ArrowLeftRight,
  History,
  Shuffle,
  Network,
  Sunset,
  Brain,
  BriefcaseBusiness,
  Feather,
  Gauge,
  Coins,
  CalendarDays,
  Scale,
  Gem,
  Compass,
  Flag,
  type LucideIcon,
} from "lucide-react";
import type { YearWrapped } from "@tokencup/contract";
import { int, pct, shortModel } from "@/lib/format";
import { harnessMeta } from "@/lib/harness";
import { dayIndex, order, roster, score, timeline, type Extras, type Player } from "./lineup";
import { fmtDate, lang } from "./ui";
import { money } from "./story";

export function modelLabel(id: string) {
  const raw = id.replace(/-\d{8}$/, "");
  if (!/^(claude-|gpt-|gemini-|kimi-|deepseek-)/i.test(raw)) return shortModel(id);
  return raw
    .replace(/(\d)-(\d)(?=-|$)/g, "$1.$2")
    .split("-")
    .map((part) =>
      part.toLowerCase() === "gpt"
        ? "GPT"
        : part.toLowerCase() === "deepseek"
          ? "DeepSeek"
          : part.charAt(0).toUpperCase() + part.slice(1),
    )
    .join(" ");
}
export const label = (p: Player) => (p.harness ? harnessMeta(p.harness).name : modelLabel(p.key));
export const copy = (zh: string, en: string) => (lang() === "zh-CN" ? zh : en);
export const req = (n: number) => copy(int(n) + " 次请求", int(n) + " requests");
export type Prize = { icon: LucideIcon; title: string; name: string; fact: string };

export function prizes(w: YearWrapped, x: Extras | null, redact: boolean) {
  const { tools, models, detailed } = roster(w, x?.omitted);
  const awards: Prize[] = [];
  const add = (icon: LucideIcon, title: string, name: string, fact: string) => awards.push({ icon, title, name, fact });
  const ranked = order(
    models.filter((m) => m.requests >= 50),
    "length",
  );
  const [long] = ranked,
    short = ranked.at(-1);
  const clock = copy("按请求量前 " + Math.min(3, models.length) + " 款", "Top " + Math.min(3, models.length) + " models");
  if (x?.night) add(MoonStar, copy("深夜搭子", "Night owl"), modelLabel(x.night.name), clock + " · 00–06h · " + req(x.night.count));
  if (long && short && score(long, "length") >= score(short, "length") * 1.25) {
    add(
      ScrollText,
      copy("长篇大论奖", "The novelist"),
      label(long),
      int(Math.round(score(long, "length"))) + copy(" 输出 tokens / 请求", " output tokens / request"),
    );
  }
  const { rows } = timeline(detailed);
  const latest = rows.at(-1);
  const elapsed = latest ? dayIndex(w.generatedMs) - dayIndex(latest.firstUsedMs) + 1 : 0;
  if (latest && models.length && rows.length > 1 && elapsed > 0 && elapsed <= 30 && latest.requests >= 50 && latest.requests >= models[0].requests * 0.2) {
    add(
      Orbit,
      copy("年度黑马", "Breakout star"),
      modelLabel(latest.model),
      copy("登场 " + elapsed + " 天 · ", "First " + elapsed + " days · ") + req(latest.requests),
    );
  }
  if (x?.instant)
    add(
      Heart,
      copy("一见钟情", "Instant favorite"),
      modelLabel(x.instant.name),
      copy("首次登场当月就登顶 · ", "Led its debut month · ") + req(x.instant.requests),
    );
  if (x?.turnover)
    add(
      ArrowLeftRight,
      copy("新旧交棒", "Changing favorites"),
      modelLabel(x.turnover.to),
      modelLabel(x.turnover.from) + copy(" 同月请求环比减少 ", " requests fell ") + pct(x.turnover.drop, 1),
    );
  if (x?.returnee)
    add(
      History,
      copy("旧爱回归", "The comeback"),
      modelLabel(x.returnee.name),
      copy("中断 " + x.returnee.gap + " 天后再见", "Back after " + x.returnee.gap + " days away"),
    );
  if (x?.together)
    add(
      Shuffle,
      copy("横跳达人", "Tool hopper"),
      fmtDate(x.together.at),
      copy("同一天用了 " + x.together.tools + " 款工具", x.together.tools + " tools in one day"),
    );
  if (x?.project)
    add(
      Network,
      copy("联合攻关", "Team effort"),
      redact ? copy("隐藏的项目", "Private project") : x.project.name,
      copy(x.project.tools + " 款工具参与同一项目", x.project.tools + " tools on one project"),
    );
  if (x?.weekend)
    add(
      Sunset,
      copy("周末限定", "Weekend regular"),
      modelLabel(x.weekend.name),
      pct(x.weekend.share, 1) + copy(" 的请求在周末", " of requests on weekends"),
    );
  const compacted = w.mostCompactedSessions[0];
  if (compacted?.compactions)
    add(
      Brain,
      copy("失忆大王", "Context marathon"),
      harnessMeta(compacted.harness).name,
      copy("本机单场压缩 " + compacted.compactions + " 次", compacted.compactions + " compactions · one local session"),
    );
  if (x?.work)
    add(
      BriefcaseBusiness,
      copy("上班搭子", "Day shift"),
      modelLabel(x.work.name),
      clock + copy(" · 工作日 9–18 点 · ", " · weekdays 9–18h · ") + req(x.work.count),
    );
  if (long && short && score(long, "length") >= score(short, "length") * 1.25) {
    add(
      Feather,
      copy("惜字如金奖", "Short and sweet"),
      label(short),
      int(Math.round(score(short, "length"))) + copy(" 输出 tokens / 请求", " output tokens / request"),
    );
  }
  const speed = detailed.filter((m) => m.speed && m.speed > 0 && m.requests >= 20).sort((a, b) => b.speed! - a.speed!);
  if (speed.length > 1 && speed[0].speed !== speed[1].speed)
    add(
      Gauge,
      copy("打字冠军", "Speed champion"),
      modelLabel(speed[0].model),
      copy("中位速度 ", "Median ") + int(Math.round(speed[0].speed!)) + " tokens/s",
    );
  const [priciest] = order(models, "cost");
  if (priciest)
    add(Coins, copy("吞金兽", "Top API value"), label(priciest), copy("API 等价费用 ", "API equivalent ") + money(priciest.cost, redact));
  if (x?.cameo)
    add(
      CalendarDays,
      copy("露水情缘", "One-day cameo"),
      modelLabel(x.cameo.name),
      fmtDate(x.cameo.at) + copy(" · 只出现一天", " · just one day"),
    );
  if (tools.length >= 2 && w.recap.requests && tools[1].requests / tools[0].requests >= 0.85) {
    add(
      Scale,
      copy("端水大师", "Even split"),
      label(tools[0]) + " / " + label(tools[1]),
      copy("两者只差 ", "Just ") + int(tools[0].requests - tools[1].requests) + copy(" 次请求", " requests apart"),
    );
  }
  const fav = models[0];
  if (fav && w.recap.requests >= fav.requests)
    add(
      Gem,
      copy("独宠指数", "Favorite share"),
      label(fav),
      pct(fav.requests / w.recap.requests, 1) + copy(" 的全年请求", " of all requests"),
    );
  if (models.length >= 3)
    add(
      Compass,
      copy("尝鲜达人", "Model explorer"),
      copy("至少 " + models.length + " 款", "At least " + models.length),
      copy("年报中有独立记录的模型", "Individually listed models"),
    );
  const last = [...rows].sort((a, b) => b.lastUsedMs - a.lastUsedMs)[0];
  if (last && rows.length > 1)
    add(
      Flag,
      copy("最后一班岗", "Last on duty"),
      modelLabel(last.model),
      copy("主要模型中最近使用 · ", "Latest among featured models · ") + fmtDate(last.lastUsedMs),
    );
  return awards;
}
