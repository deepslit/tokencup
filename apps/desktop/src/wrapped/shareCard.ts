import { rayAngle, ringColor } from "./model";

export type WrapFormat = "story" | "square";
export const WRAP_SIZE: Record<WrapFormat, { w: number; h: number }> = { story: { w: 1080, h: 1920 }, square: { w: 1080, h: 1080 } };

/** What a page puts on its share card. Every string is already final (masked when "hide money and names" is on). */
export interface ShareSpec {
  kicker: string;
  lead?: string;
  hero: string;
  unit?: string;
  sub?: string[];
  /** a small bar chart (months, hours); `hi` is highlighted */
  bars?: { values: number[]; labels?: (string | null)[]; hi?: number | null };
  /** a stacked share bar (languages, harnesses): share 0–1 with colors */
  stack?: { label: string; share: number; color: string }[];
  chips?: string[];
  tiles: { label: string; value: string; sub?: string }[];
  note?: string | null;
  tone: Tone;
}
export type Tone = [string, string, string];

export interface CardChrome {
  format: WrapFormat;
  year: number;
  title: string;
  footer: string;
}

const DISPLAY = '"Outfit Variable", "PingFang SC", "Microsoft YaHei UI", sans-serif';
const SANS = '"Manrope Variable", "PingFang SC", "Microsoft YaHei UI", sans-serif';
const INK = "#fbf7f0";
const INK2 = "rgba(251,247,240,0.78)";
const INK3 = "rgba(251,247,240,0.58)";
const P = 84;

function setup(cv: HTMLCanvasElement, o: CardChrome, tone: Tone) {
  const { w: W, h: H } = WRAP_SIZE[o.format];
  cv.width = W;
  cv.height = H;
  const c = cv.getContext("2d");
  if (!c) throw new Error("Canvas unavailable");
  const g = c.createLinearGradient(0, 0, W * 0.4, H);
  g.addColorStop(0, "#120c22");
  g.addColorStop(1, "#08060f");
  c.fillStyle = g;
  c.fillRect(0, 0, W, H);
  const glow = (x: number, y: number, r: number, col: string, a: number) => {
    const rg = c.createRadialGradient(x, y, 0, x, y, r);
    rg.addColorStop(0, col);
    rg.addColorStop(1, "transparent");
    c.globalAlpha = a;
    c.fillStyle = rg;
    c.fillRect(x - r, y - r, r * 2, r * 2);
    c.globalAlpha = 1;
  };
  glow(W * 0.05, H * 0.02, W * 0.95, tone[0], 0.75);
  glow(W * 1.0, H * 0.55, W * 0.8, tone[1], 0.6);
  glow(W * 0.3, H * 1.02, W * 0.85, tone[2], 0.55);
  c.textBaseline = "alphabetic";
  c.fillStyle = INK;
  c.font = `600 32px ${DISPLAY}`;
  c.fillText("Tokencup", P, P + 18);
  c.textAlign = "right";
  c.fillStyle = INK3;
  c.font = `500 28px ${SANS}`;
  c.fillText(o.title, W - P, P + 18);
  c.textAlign = "left";
  c.fillStyle = INK3;
  c.font = `500 24px ${SANS}`;
  c.fillText(o.footer, P, H - P + 18);
  return { c, W, H };
}

/** A page's share card, drawn straight onto a canvas (no DOM screenshot). */
export function drawPageCard(cv: HTMLCanvasElement, s: ShareSpec, o: CardChrome) {
  const g = setup(cv, o, s.tone);
  const { c, W, H } = g;
  const story = o.format === "story";
  const inner = W - P * 2;

  let y = story ? 250 : 190;
  c.fillStyle = INK3;
  c.font = `700 ${story ? 30 : 26}px ${SANS}`;
  c.fillText(s.kicker.toUpperCase(), P, y);
  if (s.lead) {
    y += story ? 70 : 54;
    c.fillStyle = INK2;
    c.font = `400 ${story ? 40 : 32}px ${SANS}`;
    y = wrap(c, s.lead, P, y, inner, story ? 52 : 42, 2);
  }
  // hero: as big as fits
  y += story ? 200 : 140;
  c.fillStyle = INK;
  c.font = `250 ${story ? 210 : 150}px ${DISPLAY}`;
  fit(c, s.hero, s.unit && !story ? inner * 0.72 : inner);
  c.fillText(s.hero, P - 6, y);
  if (s.unit) {
    const hw = c.measureText(s.hero).width;
    c.fillStyle = INK2;
    c.font = `500 ${story ? 40 : 32}px ${SANS}`;
    if (story && hw + c.measureText(s.unit).width + 24 > inner) {
      y += 64;
      c.fillText(s.unit, P, y);
    } else c.fillText(s.unit, P + hw + 20, y - 8);
  }
  for (const line of s.sub ?? []) {
    y += story ? 62 : 50;
    c.fillStyle = INK2;
    c.font = `400 ${story ? 36 : 30}px ${SANS}`;
    y = wrap(c, line, P, y, inner, story ? 48 : 40, 2);
  }

  // tiles are anchored to the bottom; charts and chips fill the gap above them
  const tiles = s.tiles.slice(0, 4);
  const cols = story ? 2 : Math.min(4, Math.max(1, tiles.length));
  const gap = 20;
  const tw = (inner - gap * (cols - 1)) / cols;
  const th = story ? 230 : 170;
  const rows = Math.ceil(tiles.length / cols);
  const tilesTop = H - (story ? 170 : 140) - rows * th - Math.max(0, rows - 1) * gap;
  let free = tilesTop - (s.note ? 70 : 30);

  if (s.chips?.length) {
    c.font = `500 ${story ? 32 : 26}px ${SANS}`;
    const lines = chipLines(c, s.chips, inner, story ? 3 : 1);
    const ch = story ? 64 : 54;
    const top = free - lines.length * (ch + 14);
    lines.forEach((ln, k) => {
      let x = P;
      for (const t of ln) {
        const w = c.measureText(t).width + 44;
        c.beginPath();
        c.roundRect(x, top + k * (ch + 14), w, ch, ch / 2);
        c.fillStyle = "rgba(255,255,255,0.1)";
        c.fill();
        c.fillStyle = INK;
        c.fillText(t, x + 22, top + k * (ch + 14) + ch / 2 + 11);
        x += w + 12;
      }
    });
    free = top - 28;
  }
  if (s.stack?.length) {
    const sh = story ? 34 : 26;
    const top = free - sh - (story ? 110 : 56);
    let x = P;
    c.save();
    c.beginPath();
    c.roundRect(P, top, inner, sh, sh / 2);
    c.clip();
    for (const seg of s.stack) {
      c.fillStyle = seg.color;
      c.fillRect(x, top, seg.share * inner + 1, sh);
      x += seg.share * inner;
    }
    c.restore();
    c.font = `500 ${story ? 28 : 22}px ${SANS}`;
    let lx = P;
    let ly = top + sh + (story ? 54 : 40);
    for (const seg of s.stack.slice(0, story ? 8 : 5)) {
      const label = `${seg.label} ${Math.round(seg.share * 100)}%`;
      const w = c.measureText(label).width + 40;
      if (lx + w > W - P) {
        if (!story) break;
        lx = P;
        ly += 44;
      }
      c.fillStyle = seg.color;
      c.beginPath();
      c.arc(lx + 9, ly - 9, 9, 0, Math.PI * 2);
      c.fill();
      c.fillStyle = INK2;
      c.fillText(label, lx + 26, ly);
      lx += w;
    }
    free = top - 30;
  }
  if (s.bars?.values.length) {
    const bh = story ? 300 : 150;
    const top = Math.min(free - bh - 40, y + (story ? 120 : 60));
    const v = s.bars.values;
    const max = Math.max(1e-9, ...v);
    const step = inner / v.length;
    const bw = step * 0.62;
    v.forEach((x, i) => {
      const h = Math.max(4, (x / max) * bh);
      c.beginPath();
      c.roundRect(P + i * step + (step - bw) / 2, top + bh - h, bw, h, Math.min(10, bw / 2));
      c.fillStyle = i === s.bars?.hi ? "#ffd166" : "rgba(255,255,255,0.32)";
      c.fill();
      const l = s.bars?.labels?.[i];
      if (l) {
        c.fillStyle = INK3;
        c.font = `500 ${story ? 24 : 20}px ${SANS}`;
        c.textAlign = "center";
        c.fillText(l, P + i * step + step / 2, top + bh + 34);
        c.textAlign = "left";
      }
    });
  }

  if (s.note) {
    c.fillStyle = INK3;
    c.font = `400 ${story ? 26 : 22}px ${SANS}`;
    c.fillText(s.note, P, tilesTop - 28);
  }
  tiles.forEach((t, i) => tile(c, P + (i % cols) * (tw + gap), tilesTop + Math.floor(i / cols) * (th + gap), tw, th, t, story));
}

export interface PosterSpec {
  kicker: string;
  /** the persona name, drawn as a title badge (no axis sliders on the poster, v2.1) */
  badge: string;
  code: string;
  /** total tokens of the year */
  hero: string;
  unit: string;
  /** the API-equivalent value, or tokens per active day when money is hidden */
  second: string;
  tiles: { label: string; value: string }[];
  /** the persona palette (personaPalette): background tones, the badge ring and its glow layers */
  palette?: [string, string, string];
  glow?: number;
  /** the year ring's rays (0–1, one per day), drawn faintly behind the hero; null under 7 active days */
  ring?: number[] | null;
}

/** The year ring, faint, around (cx, cy): one ray per day, the same geometry as the open page. */
function drawRing(c: CanvasRenderingContext2D, rays: number[], cx: number, cy: number, r0: number, R: number, alpha: number) {
  c.save();
  c.lineCap = "round";
  c.lineWidth = Math.max(2, (R / 188) * 1.7);
  rays.forEach((v, i) => {
    const a = rayAngle(i, rays.length);
    const len = v > 0 ? 6 + v * (R - r0 - 6) : 2;
    c.strokeStyle = ringColor(i / rays.length, (v > 0 ? 0.35 + 0.65 * v : 0.14) * alpha);
    c.beginPath();
    c.moveTo(cx + Math.cos(a) * r0, cy + Math.sin(a) * r0);
    c.lineTo(cx + Math.cos(a) * (r0 + len), cy + Math.sin(a) * (r0 + len));
    c.stroke();
  });
  c.restore();
}

/** The year poster: total tokens, the value line, 4 headline tiles and the persona as a badge. */
export function drawPoster(cv: HTMLCanvasElement, s: PosterSpec, o: CardChrome) {
  const pal = s.palette ?? ["#a06bff", "#ff6ba6", "#ffb547"];
  const g = setup(cv, o, pal);
  const { c, W, H } = g;
  const story = o.format === "story";
  const inner = W - P * 2;
  let y = story ? 250 : 170;
  c.fillStyle = INK3;
  c.font = `700 ${story ? 30 : 24}px ${SANS}`;
  c.fillText(s.kicker.toUpperCase(), P, y);

  // persona badge: a pill with a gradient ring, the code in small caps after the name
  y += story ? 40 : 30;
  const bh = story ? 84 : 62;
  // no persona (numbers finale): no badge, the layout stays the same
  if (s.badge) {
    c.font = `600 ${story ? 40 : 30}px ${DISPLAY}`;
    const nameW = c.measureText(s.badge).width;
    c.font = `700 ${story ? 26 : 20}px ${SANS}`;
    const codeW = s.code ? c.measureText(s.code).width + (story ? 28 : 20) : 0;
    const bw = Math.min(inner, nameW + codeW + (story ? 64 : 48));
    const ring = c.createLinearGradient(P, y, P + bw, y + bh);
    ring.addColorStop(0, pal[1]);
    ring.addColorStop(0.5, pal[0]);
    ring.addColorStop(1, pal[2]);
    // glow layers behind the badge: more for hands-off / many agents, fewer for terse
    for (let k = 0; k < (s.glow ?? 2); k++) {
      const gx = P + bw * (0.2 + 0.3 * k);
      const gr = c.createRadialGradient(gx, y + bh / 2, 0, gx, y + bh / 2, bh * (1.6 + k * 0.5));
      gr.addColorStop(0, `${pal[k % 3]}55`);
      gr.addColorStop(1, `${pal[k % 3]}00`);
      c.fillStyle = gr;
      c.fillRect(gx - bh * 3, y - bh * 2, bh * 6, bh * 5);
    }
    c.beginPath();
    c.roundRect(P, y, bw, bh, bh / 2);
    c.fillStyle = "rgba(255,255,255,0.1)";
    c.fill();
    c.lineWidth = 3;
    c.strokeStyle = ring;
    c.stroke();
    c.fillStyle = INK;
    c.font = `600 ${story ? 40 : 30}px ${DISPLAY}`;
    fit(c, s.badge, bw - codeW - (story ? 64 : 48));
    c.fillText(s.badge, P + (story ? 32 : 24), y + bh / 2 + (story ? 14 : 11));
    if (s.code) {
      c.fillStyle = pal[1];
      c.font = `700 ${story ? 26 : 20}px ${SANS}`;
      c.fillText(s.code, P + bw - codeW - (story ? 16 : 12) + (story ? 14 : 10) - 10, y + bh / 2 + (story ? 10 : 8));
    }
  }
  const cols = story ? 2 : 4;
  const gap = 20;
  const th = story ? 230 : 160;
  const tw = (inner - gap * (cols - 1)) / cols;
  const rows = Math.ceil(Math.min(4, s.tiles.length) / cols);
  const top = H - (story ? 170 : 130) - rows * th - (rows - 1) * gap;

  // the hero block is centred in what is left between the badge and the tiles
  const free = y + bh;
  const block = story ? 230 + 76 + 92 : 160 + 70;
  y = free + Math.max(story ? 220 : 170, (top - free - block) / 2 + (story ? 200 : 140));
  // the year ring sits faintly behind the hero
  if (s.ring) {
    const R = story ? 420 : 300;
    drawRing(c, s.ring, story ? W - P - R * 0.55 : W - P - R * 0.7, story ? y - 120 : (free + top) / 2, R * 0.4, R, 0.32);
  }
  c.fillStyle = INK;
  c.font = `250 ${story ? 230 : 160}px ${DISPLAY}`;
  fit(c, s.hero, inner * (story ? 1 : 0.7));
  c.fillText(s.hero, P - 8, y);
  const hw = c.measureText(s.hero).width;
  c.fillStyle = INK2;
  c.font = `500 ${story ? 44 : 34}px ${SANS}`;
  if (story) {
    y += 76;
    c.fillText(s.unit, P, y);
  } else c.fillText(s.unit, P + hw + 20, y - 10);
  y += story ? 92 : 70;
  const vg = c.createLinearGradient(P, y - 60, P + inner * 0.7, y);
  vg.addColorStop(0, "#ffd58a");
  vg.addColorStop(1, "#ff9fc4");
  c.fillStyle = vg;
  c.font = `500 ${story ? 54 : 40}px ${DISPLAY}`;
  fit(c, s.second, inner);
  c.fillText(s.second, P, y);
  s.tiles.slice(0, 4).forEach((t, i) => tile(c, P + (i % cols) * (tw + gap), top + Math.floor(i / cols) * (th + gap), tw, th, t, story));
}

function tile(c: CanvasRenderingContext2D, x: number, y: number, w: number, h: number, t: { label: string; value: string; sub?: string }, story: boolean) {
  c.beginPath();
  c.roundRect(x, y, w, h, 34);
  c.fillStyle = "rgba(255,255,255,0.08)";
  c.fill();
  c.strokeStyle = "rgba(255,255,255,0.12)";
  c.lineWidth = 2;
  c.stroke();
  c.fillStyle = INK;
  c.font = `400 ${story ? 76 : 50}px ${DISPLAY}`;
  fit(c, t.value, w - 56);
  c.fillText(t.value, x + 28, y + (story ? 104 : 74));
  c.fillStyle = INK3;
  c.font = `500 ${story ? 28 : 21}px ${SANS}`;
  fit(c, t.label, w - 56);
  c.fillText(t.label, x + 30, y + (story ? 158 : 112));
  if (t.sub) {
    c.font = `400 ${story ? 24 : 18}px ${SANS}`;
    fit(c, t.sub, w - 56);
    c.fillText(t.sub, x + 30, y + h - (story ? 30 : 22));
  }
}

function chipLines(c: CanvasRenderingContext2D, chips: string[], max: number, maxLines: number): string[][] {
  const out: string[][] = [[]];
  let x = 0;
  for (const t of chips) {
    const w = c.measureText(t).width + 56;
    if (x + w > max && out[out.length - 1].length) {
      if (out.length >= maxLines) break;
      out.push([]);
      x = 0;
    }
    out[out.length - 1].push(t);
    x += w;
  }
  return out;
}

/** Shrink the current font until `s` fits in `max`. */
function fit(c: CanvasRenderingContext2D, s: string, max: number) {
  // the browser drops a normal weight ("400") when it serialises `font`, so the prefix is optional
  const m = /^(.*?)(\d+(?:\.\d+)?)px (.*)$/.exec(c.font);
  if (!m) return;
  let size = Number(m[2]);
  while (size > 14 && c.measureText(s).width > max) {
    size -= 2;
    c.font = `${m[1]}${size}px ${m[3]}`;
  }
}

/** Greedy wrap by character (CJK + Latin). Returns the last baseline. */
function wrap(c: CanvasRenderingContext2D, s: string, x: number, y: number, max: number, lh: number, maxLines = 4): number {
  let line = "";
  let n = 0;
  for (const ch of s) {
    if (c.measureText(line + ch).width > max && line) {
      if (++n >= maxLines) {
        c.fillText(line.slice(0, -1) + "…", x, y);
        return y;
      }
      c.fillText(line, x, y);
      line = ch.trimStart();
      y += lh;
    } else line += ch;
  }
  if (line) c.fillText(line, x, y);
  return y;
}
