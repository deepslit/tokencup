import type { RecapReport } from "@tokencup/contract";
import { clock, int, shortModel, tokens, totalTokens, usd } from "@/lib/format";
import { costKind, recapMix } from "@/lib/price";
import { hourlyCoverage } from "@/lib/periodComparison";

export type ShareFormat = "story" | "square";
export const SHARE_SIZE: Record<ShareFormat, { w: number; h: number }> = { story: { w: 1080, h: 1920 }, square: { w: 1080, h: 1080 } };

export interface ShareText {
  personaTitle: string;
  personaDesc: string;
  equivalence: string | null;
  kicker: string;
  label: string;
  apiValue: string;
  /** instead of $0 when no request has a price */
  noPrice: string;
  activeDays: string;
  streak: string;
  sessions: string;
  topModel: string;
  topProject: string;
  latestNight: string;
  footer: string;
  incompleteHours: string;
  redacted: string;
}

const DISPLAY = '"Outfit Variable", "PingFang SC", "Microsoft YaHei UI", sans-serif';
const SANS = '"Manrope Variable", "PingFang SC", "Microsoft YaHei UI", sans-serif';

/**
 * Draws the recap share card straight onto a canvas (no DOM screenshot, so it
 * is pixel-identical everywhere): porcelain ground with soft glows, or the
 * ink "festive" skin for the yearly recap.
 */
export function drawShareCard(cv: HTMLCanvasElement, r: RecapReport, o: { format: ShareFormat; festive: boolean; redact: boolean; text: ShareText }) {
  const { w: W, h: H } = SHARE_SIZE[o.format];
  cv.width = W;
  cv.height = H;
  const c = cv.getContext("2d");
  if (!c) throw new Error("Canvas unavailable");
  const story = o.format === "story";
  const ink = o.festive ? "#f4f2ee" : "#1b1e24";
  const ink3 = o.festive ? "rgba(244,242,238,0.55)" : "rgba(27,30,36,0.5)";
  const P = 88;

  // ground
  const g = c.createLinearGradient(0, 0, W, H);
  if (o.festive) {
    g.addColorStop(0, "#14161b");
    g.addColorStop(1, "#22252e");
  } else {
    g.addColorStop(0, "#f7f5f1");
    g.addColorStop(1, "#e9ecf1");
  }
  c.fillStyle = g;
  c.fillRect(0, 0, W, H);
  const glow = (x: number, y: number, rad: number, col: string) => {
    const rg = c.createRadialGradient(x, y, 0, x, y, rad);
    rg.addColorStop(0, col);
    rg.addColorStop(1, "transparent");
    c.fillStyle = rg;
    c.fillRect(x - rad, y - rad, rad * 2, rad * 2);
  };
  const a = o.festive ? 0.55 : 0.4;
  glow(W * 0.08, H * 0.1, W * 0.7, `rgba(152,120,255,${a})`);
  glow(W * 0.95, H * 0.62, W * 0.75, `rgba(255,128,96,${a})`);
  glow(W * 0.55, H * 0.98, W * 0.6, `rgba(255,190,90,${a * 0.8})`);

  // header
  c.fillStyle = ink;
  c.font = `600 34px ${DISPLAY}`;
  c.textBaseline = "alphabetic";
  c.fillText("Tokencup", P, P + 20);
  c.font = `500 28px ${SANS}`;
  c.fillStyle = ink3;
  c.textAlign = "right";
  c.fillText(o.text.label, W - P, P + 20);
  c.textAlign = "left";

  let y = story ? 300 : 210;
  c.font = `600 26px ${SANS}`;
  c.fillStyle = ink3;
  spaced(c, o.text.kicker.toUpperCase(), P, y, 5);
  y += story ? 100 : 78;
  c.fillStyle = ink;
  c.font = `300 ${story ? 104 : 80}px ${DISPLAY}`;
  c.fillText(o.text.personaTitle, P, y);
  if (story) {
    c.font = `400 34px ${SANS}`;
    c.fillStyle = ink3;
    y = wrap(c, o.text.personaDesc, P, y + 70, W - P * 2, 48);
  }

  // big number
  y += story ? 230 : 150;
  const tot = totalTokens(r.tokens);
  c.font = `200 ${story ? 230 : 170}px ${DISPLAY}`;
  const big = tokens(tot, 2);
  if (o.festive) {
    const tg = c.createLinearGradient(P, y - 200, P + 700, y);
    tg.addColorStop(0, "#ffd58a");
    tg.addColorStop(0.5, "#ff8a6b");
    tg.addColorStop(1, "#b79bff");
    c.fillStyle = tg;
  } else c.fillStyle = ink;
  c.fillText(big, P - 8, y);
  const bw = c.measureText(big).width;
  c.font = `500 34px ${SANS}`;
  c.fillStyle = ink3;
  c.fillText("tokens", P + bw + 12, y - 12);
  if (o.text.equivalence) {
    c.font = `400 34px ${SANS}`;
    c.fillStyle = ink;
    c.fillText(o.text.equivalence, P, y + 70);
  }

  // stats panels
  y += story ? 150 : 120;
  const stats: [string, string][] = [
    [o.text.apiValue, costKind(recapMix(r)) === "none" ? o.text.noPrice : usd(r.costUsd, { compact: true, decimals: 0 })],
    [o.text.activeDays, int(r.activeDays)],
    [o.text.streak, String(r.longestStreakDays)],
    [o.text.sessions, int(r.sessions)],
  ];
  const cols = story ? 2 : 4;
  const gap = 20;
  const pw = (W - P * 2 - gap * (cols - 1)) / cols;
  const ph = story ? 180 : 150;
  stats.forEach(([k, v], i) => {
    const x = P + (i % cols) * (pw + gap);
    const yy = y + Math.floor(i / cols) * (ph + gap);
    rr(c, x, yy, pw, ph, 36);
    c.fillStyle = o.festive ? "rgba(255,255,255,0.06)" : "rgba(255,255,255,0.62)";
    c.fill();
    c.strokeStyle = o.festive ? "rgba(255,255,255,0.08)" : "rgba(255,255,255,0.9)";
    c.lineWidth = 2;
    c.stroke();
    c.fillStyle = ink3;
    c.font = `500 ${story ? 28 : 24}px ${SANS}`;
    c.fillText(k, x + 32, yy + (story ? 58 : 50));
    c.fillStyle = ink;
    c.font = `300 ${story ? 72 : 58}px ${DISPLAY}`;
    c.fillText(v, x + 30, yy + ph - 34);
  });
  y += Math.ceil(stats.length / cols) * (ph + gap) + (story ? 40 : 20);

  // highlights (story only)
  if (story) {
    const rows: [string, string][] = [];
    if (r.favoriteModel) rows.push([o.text.topModel, shortModel(r.favoriteModel)]);
    if (r.topProject) rows.push([o.text.topProject, o.redact ? o.text.redacted : r.topProject.name]);
    if (r.latestNightMs) rows.push([o.text.latestNight, clock(r.latestNightMs)]);
    for (const [k, v] of rows) {
      c.fillStyle = ink3;
      c.font = `500 30px ${SANS}`;
      c.fillText(k, P, y + 40);
      c.fillStyle = ink;
      c.font = `400 40px ${DISPLAY}`;
      c.textAlign = "right";
      c.fillText(v, W - P, y + 42);
      c.textAlign = "left";
      c.fillStyle = o.festive ? "rgba(255,255,255,0.08)" : "rgba(27,30,36,0.08)";
      c.fillRect(P, y + 72, W - P * 2, 2);
      y += 96;
    }
  }

  // series bars
  const top = story ? H - 330 : H - 210;
  const bh = story ? 170 : 110;
  const pts = hourlyCoverage(r) === "complete" ? r.series : null;
  if (!pts) {
    c.fillStyle = ink3;
    c.font = `500 28px ${SANS}`;
    c.fillText(o.text.incompleteHours, P, top + bh / 2, W - P * 2);
  } else {
    const max = Math.max(1, ...pts.map((p) => p.tokens));
    const slot = (W - P * 2) / Math.max(1, pts.length);
    const w = Math.max(3, Math.min(36, slot * 0.6));
    pts.forEach((p, i) => {
      const h = Math.max(4, (p.tokens / max) * bh);
      rr(c, P + i * slot + (slot - w) / 2, top + bh - h, w, h, Math.min(w / 2, 10));
      c.fillStyle = o.festive ? `rgba(255,160,110,${0.35 + (0.65 * p.tokens) / max})` : `rgba(27,30,36,${0.15 + (0.75 * p.tokens) / max})`;
      c.fill();
    });
  }
  c.fillStyle = ink3;
  c.font = `500 24px ${SANS}`;
  c.fillText(o.text.footer, P, H - P + 20);
}

function rr(c: CanvasRenderingContext2D, x: number, y: number, w: number, h: number, r: number) {
  c.beginPath();
  c.roundRect(x, y, w, h, r);
}

function spaced(c: CanvasRenderingContext2D, s: string, x: number, y: number, sp: number) {
  for (const ch of s) {
    c.fillText(ch, x, y);
    x += c.measureText(ch).width + sp;
  }
}

/** Greedy wrap by character (works for CJK and Latin). Returns the last baseline. */
function wrap(c: CanvasRenderingContext2D, s: string, x: number, y: number, max: number, lh: number): number {
  let line = "";
  for (const ch of s) {
    if (c.measureText(line + ch).width > max && line) {
      c.fillText(line, x, y);
      line = ch.trimStart();
      y += lh;
    } else line += ch;
  }
  if (line) c.fillText(line, x, y);
  return y;
}
