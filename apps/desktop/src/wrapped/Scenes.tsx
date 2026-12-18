import type { NamedCount, WrappedMoney } from "@tokencup/contract";
import { useId, useState } from "react";
import { EyeOff, FolderCode } from "lucide-react";
import { int, usd } from "@/lib/format";
import { lang, fmtDay } from "./ui";
import { purchasingPower, type ReferenceItem } from "./model";

const tr = (zh: string, en: string) => (lang() === "zh-CN" ? zh : en);
const paints = ["#a2ecff", "#cbbaff", "#ffb598", "#ffe195", "#93f7c6"];

function Car({ color }: { color: string }) {
  const paint = useId();
  return (
    <svg viewBox="0 0 330 136" fill="none" style={{ color }}>
      <defs>
        <linearGradient id={paint} x1="0" y1="0" x2="0" y2="1">
          <stop stopColor="white" />
          <stop offset=".45" stopColor="currentColor" />
          <stop offset=".54" stopColor="currentColor" />
          <stop offset="1" stopColor="#4073a8" />
        </linearGradient>
      </defs>
      <ellipse cx="164" cy="116" rx="151" ry="7" fill="#01091a" opacity=".55" />
      <path
        d="M20 69 15 56 51 50C92 35 112 17 163 19Q193 19 248 54C266 58 296 61 307 74L315 91 310 102Q273 110 213 108L63 107 19 99Q5 88 20 69Z"
        fill={"url(#" + paint + ")"}
        stroke="white"
        strokeWidth="1.8"
      />
      <path d="M55 53C104 29 122 21 163 23Q197 25 242 56L96 55Z" fill="#142337" stroke="#264055" strokeWidth="3" />
      <path d="M150 26Q120 25 85 45L146 33M165 28Q193 31 222 49L191 43Z" fill="#89d4eb" opacity=".48" />
      <path d="M157 24 161 55M98 35 107 54" stroke="#102033" strokeWidth="4" />
      <path d="M23 70Q178 62 240 65L300 69 287 83Q209 70 87 80Z" fill="white" opacity=".25" />
      <path d="M96 54Q87 66 109 99L216 99 226 64 213 53M160 55 163 99" stroke="#223a55" opacity=".55" />
      <path d="M107 62h12m55 1h12" stroke="#283e57" strokeWidth="2.3" strokeLinecap="round" />
      <path d="M17 60 51 63 42 70 20 68" fill="#ec4f68" />
      <path d="M274 64 303 71 311 80 285 74Z" fill="#efffff" stroke="#457589" strokeWidth="2" />
      <path d="M289 98 313 92 309 100 285 104M89 103H229L229 109H92Z" fill="#19253a" />
      {[66, 255].map((x) => (
        <g key={x} transform={"translate(" + x + " 96)"}>
          <circle r="26" fill="#0d1220" stroke="#1c3149" strokeWidth="2" />
          <circle r="18" stroke="#d9effd" fill="#28374c" strokeWidth="2" />
          <g className="wb-axle">
            {Array.from({ length: 9 }, (_, j) => (
              <path key={j} transform={"rotate(" + 40 * j + ")"} d="M-1 0 -8 -15 -2 -17 2 0Z" fill="#afc2db" />
            ))}
          </g>
          <circle r="4" fill="#ecf6ff" />
        </g>
      ))}
    </svg>
  );
}

function Laptop({ color }: { color: string }) {
  const sky = useId();
  return (
    <svg viewBox="0 0 168 112" fill="none" style={{ color }}>
      <defs>
        <linearGradient id={sky} x1="0" y1="1" x2="0.9" y2="0">
          <stop stopColor="#2f216a" />
          <stop offset=".65" stopColor="#21557f" />
          <stop offset="1" stopColor="currentColor" />
        </linearGradient>
      </defs>
      <g className="wb-lid">
        <rect x="15" y="9" width="138" height="89" rx="7" stroke="#d1e3f4" strokeWidth="2" fill="#0b1021" />
        <rect x="20" y="14" width="128" height="78" rx="3" fill={"url(#" + sky + ")"} />
        <path d="M20 70Q46 98 88 53T148 30V56Q128 42 85 73T20 87Z" fill="currentColor" opacity=".85" />
        <path d="M20 42Q46 91 83 62T148 55V68Q123 53 87 75T20 73Z" fill="#fff" opacity=".42" />
        <path d="M20 78Q37 39 87 73T148 51V89Q148 92 145 92H23Q20 92 20 89Z" fill="currentColor" opacity=".5" />
        <path d="M74 13h20v3q0 3-3 3H77q-3 0-3-3Z" fill="#0b1021" />
      </g>
      <path d="M4 96H164Q161 104 152 104H16Q7 104 4 96" fill="#b2c4d3" />
      <path d="M5 96h158" stroke="white" strokeWidth="3" />
      <path d="M70 95h28l-3 4H73Z" fill="#516378" />
    </svg>
  );
}

function Drawing({ kind, index }: { kind: ReferenceItem; index: number }) {
  const color = paints[index % paints.length];
  if (kind === "car") return <Car color={color} />;
  if (kind === "mac") return <Laptop color={color} />;
  if (kind === "gamepad")
    return (
      <svg viewBox="0 0 100 75" fill="none" style={{ color }}>
        <path
          d="M13 24Q16 7 32 11L40 14H60L68 11Q84 7 87 24L96 56Q96 72 84 68L64 52H36L16 68Q4 72 4 56Z"
          fill="currentColor"
          stroke="white"
          strokeWidth="2"
        />
        <path d="M23 31h16m-8-8v16" stroke="#172744" strokeWidth="5" strokeLinecap="round" />
        <circle cx="67" cy="33" r="4" fill="#243354" />
        <circle cx="77" cy="26" r="4" fill="#da5275" />
      </svg>
    );
  return (
    <svg viewBox="0 0 74 100" fill="none" style={{ color: paints[index % paints.length] }}>
      {kind === "phone" ? (
        <g transform="rotate(9 37 50)">
          <rect x="13" y="5" width="48" height="91" rx="10" fill="#111327" stroke="currentColor" strokeWidth="2" />
          <rect x="16" y="8" width="42" height="85" rx="8" fill="currentColor" />
          <path d="M16 28Q52 18 58 68V85Q58 93 50 93H24Q16 93 16 85Z" fill="#171354" fillOpacity=".35" />
          <path d="M16 85Q16 42 58 36V85Q58 93 50 93H24Q16 93 16 85" fill="#121038" fillOpacity=".55" />
          <path d="M16 78Q31 51 58 73V85Q58 93 50 93H24Q16 93 16 85" fill="currentColor" opacity=".8" />
          <rect x="28" y="11" width="18" height="5" rx="2.5" fill="#101126" />
          <path d="M30 89h14" stroke="white" strokeLinecap="round" />
        </g>
      ) : kind === "headset" ? (
        <g stroke="currentColor" strokeWidth="6">
          <path d="M8 60V46a29 29 0 0 1 58 0v14" />
          <path d="M18 26Q37 8 56 26" strokeWidth="11" strokeLinecap="round" />
          {[10, 49].map((x) => (
            <rect key={x} x={x} y="50" width="15" height="31" rx="7" fill="#242044" />
          ))}
        </g>
      ) : (
        <g transform="rotate(-8 37 50)">
          <path d="M27 22Q32 17 28 11M41 22Q46 17 42 11" stroke="white" strokeWidth="2" strokeLinecap="round" />
          <path fill="#fff" d="M12 32h50l-7 56q-18 6-36 0z" />
          <path fill="currentColor" d="M13 44h48l-4 31H17z" />
          <path fill="#24183c" d="M8 27h58v8H8zM13 23h48v5H13z" />
          <ellipse cx="37" cy="60" rx="7" ry="10" fill="#4e2841" transform="rotate(35 37 60)" />
          <path d="M42 52q-9 2-10 16" stroke="currentColor" strokeWidth="1.5" />
        </g>
      )}
    </svg>
  );
}

export function objectName(item: ReferenceItem, count: number) {
  const zh = { car: "辆特斯拉", mac: "台 MacBook", phone: "部 iPhone", headset: "副耳机", gamepad: "个游戏手柄", coffee: "杯咖啡" };
  const en = { car: "Tesla", mac: "MacBook", phone: "iPhone", headset: "headset", gamepad: "controller", coffee: "coffee" };
  return int(count) + " " + tr(zh[item], en[item] + (count === 1 ? "" : "s"));
}

function Objects({ item, n, delay = 0 }: { item: ReferenceItem; n: number; delay?: number }) {
  const wide = item === "mac" || item === "car" || item === "gamepad";
  const columns = delay > 0 ? n : wide ? Math.ceil(Math.sqrt(n * 0.85)) : Math.min(5, n);
  return (
    <div
      className="wb-objects"
      data-kind={item}
      aria-hidden="true"
      style={{ gridTemplateColumns: "repeat(" + columns + ",minmax(0,1fr))", width: wide ? "100%" : Math.min(100, n * 34) + "%" }}
    >
      {Array.from({ length: n }, (_, i) => (
        <i
          key={i}
          className={item === "car" ? "wb-drive" : item === "mac" ? "wb-boot" : "wb-pop"}
          style={{ animationDelay: delay + 0.14 + i * 0.065 + "s" }}
        >
          <Drawing kind={item} index={i} />
        </i>
      ))}
    </div>
  );
}

export function PriceScene({ money, hide }: { money: WrappedMoney; hide: boolean }) {
  const [peak, setPeak] = useState(false);
  if (hide)
    return (
      <div className="wb-secret">
        <EyeOff size={30} strokeWidth={1.4} />
        {tr("点右上角的眼睛，看看这些用量能换来什么", "Use the eye above to see what this usage could buy")}
      </div>
    );
  const day = money.priciestDay;
  const annual = purchasingPower(money.apiEquivalentUsd);
  if (!annual) return null;
  const oneDay = day && purchasingPower(day.costUsd);
  const showDay = !!(peak && oneDay && day);
  const p = showDay ? oneDay : annual;
  const name = objectName(p.item, p.count);
  const extra = p.extra;
  return (
    <div className="wb-price">
      {oneDay && (
        <div className="wb-toggle">
          {[false, true].map((v) => (
            <button type="button" key={String(v)} aria-pressed={v === showDay} onClick={() => setPeak(v)}>
              {v ? tr("最贵的一天", "Peak day") : tr("全年", "Year")}
            </button>
          ))}
        </div>
      )}
      <div
        key={String(showDay)}
        className="wb-display"
        style={{ gridTemplateRows: extra ? "minmax(0,1.6fr) minmax(0,1fr)" : "minmax(0,1fr)" }}
      >
        <Objects item={p.item} n={p.drawings} />
        {extra && <Objects item={extra.item} n={extra.count} delay={0.76} />}
      </div>
      <div aria-live="polite">
        <div className="text-sm text-white/80">
          {showDay ? fmtDay(day.date) + " · " + usd(day.costUsd) : tr("按全年 API 等价费用算", "At annual API prices")}
        </div>
        <div className="wb-name">
          {tr("够买 ", "Enough for ")}
          {name}
        </div>
        {extra && (
          <div className="mt-1 text-base text-[#adf9db]">
            {tr("余下的还够买 ", "Plus ")}
            {objectName(extra.item, extra.count)}
          </div>
        )}
        <p className="mt-2 text-xs text-white/70">
          {tr("假设单价 ", "Assumed price ")}
          {usd(p.price, { decimals: 0 })}
          {extra && " / " + usd(extra.price, { decimals: 0 })}
          {tr(" · 仅作类比", " · illustrative only")}
          {p.bundle > 1 && tr(" · 每个图标代表 " + int(p.bundle) + " 件", " · each icon × " + int(p.bundle))}
          {p.rest > 0 && tr("，另有 " + int(p.rest) + " 件", " plus " + int(p.rest) + " more")}
        </p>
      </div>
    </div>
  );
}

// Only the aggregated, short, repeated user messages from the local report.
// Never render original text to hidden nodes, titles or aria labels in private mode.
export function Messages({ phrases, hide }: { phrases: NamedCount[]; hide: boolean }) {
  return (
    <div className="wb-messages">
      {phrases.map(({ name, count }, i) => (
        <div key={i} className="wb-bubble wb-pop" style={{ animationDelay: 0.12 + i * 0.13 + "s" }}>
          <span>{hide ? "••••" : name}</span>
          <small>×{int(count)}</small>
        </div>
      ))}
    </div>
  );
}

export function Projects({ projects, hide }: { projects: NamedCount[]; hide: boolean }) {
  const top = projects[0].count;
  return (
    <div className="wb-projects">
      <div className="mb-1 flex items-center gap-2 text-sm text-white/75">
        <FolderCode size={18} />
        {tr("项目里的新增行数", "Lines added by project")}
      </div>
      {projects.slice(0, 5).map(({ name, count }, i) => (
        <div key={i} className="wb-folder" style={{ animationDelay: i * 0.115 + 0.12 + "s", color: paints[i] }}>
          <span className="truncate">{hide ? tr("项目 ", "Project ") + String(i + 1).padStart(2, "0") : name}</span>
          <b>+{int(count)}</b>
          <i style={{ width: Math.min(100, (count / Math.max(1, top)) * 100) + "%", animationDelay: i * 0.115 + 0.24 + "s" }} />
        </div>
      ))}
    </div>
  );
}
