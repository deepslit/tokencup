import type { ReferenceItem } from "./model";
import { WRAP_SIZE, signature, fit, drawRing, type CardChrome, type PosterSpec } from "./shareCard";

const display = '"Outfit Variable", "Microsoft YaHei UI", sans-serif';
const body = '"Manrope Variable", "Microsoft YaHei UI", sans-serif';
type Context = CanvasRenderingContext2D;
const ivory = "#fffaf0";

function gleam(c: Context, x: number, y: number, r: number, color: string) {
  c.save();
  c.translate(x, y);
  c.scale(r, r);
  c.fillStyle = color;
  c.fill(new Path2D("M0 -1Q.07 -.08 .8 0Q.07 .08 0 1Q-.07 .08 -.8 0Q-.07 -.08 0 -1"));
  c.restore();
}

function aura(c: Context, x: number, y: number, r: number, paint: string, alpha: number) {
  const glow = c.createRadialGradient(x, y, 0, x, y, r);
  glow.addColorStop(0, paint);
  glow.addColorStop(1, paint + "00");
  c.save();
  c.globalAlpha = alpha;
  c.fillStyle = glow;
  c.fillRect(x - r, y - r, r * 2, r * 2);
  c.restore();
}

// Enamel miniatures on the collectible's foreground orbit.
function miniature(c: Context, kind: ReferenceItem, x: number, y: number, size: number, angle: number, hue: string) {
  c.save();
  c.translate(x, y);
  c.rotate(angle);
  c.scale(size / 100, size / 100);
  const gloss = c.createLinearGradient(0, -40, 20, 36);
  gloss.addColorStop(0, ivory);
  gloss.addColorStop(0.46, hue);
  gloss.addColorStop(1, "#8585d1");
  const ink = "#161737";
  const path = (d: string, color: string | CanvasGradient) => {
    c.fillStyle = color;
    c.fill(new Path2D(d));
  };
  const rect = (x: number, y: number, w: number, h: number, r: number, color: string | CanvasGradient) => {
    c.beginPath();
    c.roundRect(x, y, w, h, r);
    c.fillStyle = color;
    c.fill();
  };
  const circle = (x: number, y: number, r: number, color: string | CanvasGradient) => {
    c.beginPath();
    c.arc(x, y, r, 0, Math.PI * 2);
    c.fillStyle = color;
    c.fill();
  };
  c.shadowColor = "#04011a99";
  c.shadowBlur = 10;
  c.shadowOffsetY = 6;
  switch (kind) {
    case "car":
      path("M-84 -1L-66 -6Q-9 -51 43 -10Q89 -2 85 16L80 22H-80Q-87 16-84 -1", gloss);
      c.shadowColor = "transparent";
      path("M-53 -8Q-25 -26 -9 -23L-8 -8ZM-4 -23Q9 -23 35 -9H-3Z", ink);
      path("M-80 -1L-65 1L-66 6H-79Z", "#ee4656");
      path("M59 -3L76 1L81 6H72Z", ivory);
      for (const xx of [-51, 54]) {
        circle(xx, 18, 15, ink);
        circle(xx, 18, 9, gloss);
        circle(xx, 18, 4, ink);
      }
      break;
    case "mac":
    case "phone": {
      const laptop = kind === "mac",
        w = laptop ? 56 : 26,
        h = laptop ? 36 : 48;
      rect(-w, -h, w * 2, h * 2, 7, gloss);
      c.shadowColor = "transparent";
      rect(-w + 2, -h + 2, w * 2 - 4, h * 2 - 4, 6, ink);
      rect(-w + 5, -h + 5, w * 2 - 10, h * 2 - 10, 4, gloss);
      c.save();
      c.clip();
      path("M-60 10Q0 -50 56 15V45H-60Z", "#4d46a6");
      path("M-60 6Q-10 53 56 -28V45H-60Z", "#292c6d");
      path("M-60 14Q-22 61 56 -10V46H-60Z", hue);
      c.restore();
      rect(-9, -h + 3, 18, 6, 3, ink);
      if (laptop) path("M-67 34H67Q65 42 54 42H-54Q-65 42-67 34", ivory);
      break;
    }
    case "headset":
      c.beginPath();
      c.arc(0, 0, 34, Math.PI, 2 * Math.PI);
      c.lineWidth = 9;
      c.strokeStyle = gloss;
      c.stroke();
      for (const xx of [-33, 33]) rect(xx - 11, -6, 22, 41, 10, gloss);
      break;
    case "gamepad":
      path("M-49 18L-40 -15Q-37 -33-14 -25H14Q37 -33 40 -15L49 18Q49 43 20 20H-20Q-49 43-49 18", gloss);
      c.shadowColor = "transparent";
      rect(-33, -6, 20, 6, 2, ink);
      rect(-26, -13, 6, 20, 2, ink);
      circle(24, -3, 6, ink);
      circle(13, 5, 4, "#ff767e");
      break;
    case "coffee":
      path("M-29 -26H29L22 41Q0 47-22 41Z", gloss);
      c.shadowColor = "transparent";
      rect(-34, -33, 68, 11, 3, ivory);
      path("M-27 -8H27L24 24H-24Z", "#472048");
      gleam(c, 0, 7, 13, ivory);
  }
  c.restore();
}

function souvenirs(c: Context, m: NonNullable<PosterSpec["memento"]>, x: number, y: number, story: boolean, accent: string) {
  const n = m.count > 20 ? 1 : m.count;
  const items = Array.from({ length: n }, () => m.item);
  if (m.extra) for (let i = 0; i < m.extra.count; i++) items.push(m.extra.item);
  const space = Math.min(m.item === "car" ? 200 : 130, (story ? 796 : 488) / items.length);
  const scale = Math.min(story ? 114 : 89, space * (m.item === "car" ? 0.54 : m.item === "mac" ? 0.76 : 1.08));
  items.forEach((kind, i) => {
    const d = i - (items.length - 1) / 2;
    const slope = d / items.length;
    miniature(c, kind, x + d * space, y - 95 * slope * slope, scale, slope * -0.62, [accent, "#ffc18d", "#dab2ff"][i % 3]);
  });
}

export function drawPoster(cv: HTMLCanvasElement, s: PosterSpec, o: CardChrome) {
  const { w: W, h: H } = WRAP_SIZE[o.format];
  cv.width = W;
  cv.height = H;
  const c = cv.getContext("2d");
  if (!c) throw new Error("Canvas unavailable");
  const story = o.format === "story",
    e = s.edition;
  const base = e?.base ?? "#1d235e",
    light = e?.light ?? "#7656ed",
    accent = e?.accent ?? "#8dedff";
  const x = story ? W / 2 : 740,
    y = story ? 905 : 493,
    radius = story ? 456 : 299;
  const night = e?.code[1] !== "D";
  const bg = c.createLinearGradient(0, 0, W * 0.25, H);
  bg.addColorStop(0, base);
  bg.addColorStop(0.47, light);
  bg.addColorStop(0.78, base);
  bg.addColorStop(1, "#090920");
  c.fillStyle = bg;
  c.fillRect(0, 0, W, H);
  aura(c, 0, 0, W * 0.91, "#080921", 0.87);
  aura(c, x, y, radius * 1.45, accent, 0.7);
  aura(c, x + radius * 0.6, y - radius * 0.4, radius * 0.98, night ? "#b69bff" : "#ffedbc", 0.84);
  if (!story) aura(c, 0, 484, 640, "#0d0b28", 0.9);

  // Deterministic sky, stable between redraws. The outer dial follows actual daily activity.
  let seed = (e?.index ?? 16) + o.year * 127;
  const random = () => {
    seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
    return seed / 4294967296;
  };
  for (let i = 0; i < 200; i++) {
    c.fillStyle = "rgba(255,255,255," + (0.14 + random() * 0.52) + ")";
    const z = random() * 2 + 0.5;
    c.fillRect(random() * W, random() * H, z, z);
  }
  if (s.ring) drawRing(c, s.ring, x, y, radius * 0.91, radius * 1.16, 0.34);
  c.save();
  c.translate(x, y);
  for (let j = 0; j < 3; j++) {
    c.beginPath();
    c.ellipse(0, 0, radius * (1 + j * 0.055), radius * (j === 2 ? 0.41 : 1 + j * 0.055), -0.33, 0, 2 * Math.PI);
    c.strokeStyle = j === 2 ? "#fffcf999" : "#fffcf942";
    c.lineWidth = j === 2 ? 3 : 1.6;
    c.stroke();
  }
  for (let i = 0; i < 12; i++) {
    const a = (i * Math.PI) / 6;
    if (!story && Math.cos(a) < -0.72) continue;
    gleam(c, Math.cos(a) * radius * 1.05, Math.sin(a) * radius * 1.05, i % 3 ? 9 : 21, ivory);
  }
  c.restore();
  if (!story) aura(c, 276, 440, 292, "#111333", 0.48);

  const foil = c.createLinearGradient(0, 0, W, H * 0.4);
  ["#8af7ff", "#f7f0ff", "#f9c4f3", "#fff1c8", "#84e7ff", "#ae9afe"].forEach((col, i) => foil.addColorStop(i / 5, col));
  c.beginPath();
  c.roundRect(21, 21, W - 42, H - 42, 48);
  c.strokeStyle = foil;
  c.lineWidth = 4;
  c.stroke();
  c.beginPath();
  c.roundRect(32, 32, W - 64, H - 64, 40);
  c.strokeStyle = "#fff6";
  c.lineWidth = 1;
  c.stroke();
  c.fillStyle = ivory;
  c.font = "600 28px " + display;
  c.letterSpacing = "3px";
  c.fillText(o.year + "   /   VIBECODING", 73, 96);
  c.textAlign = "right";
  c.fillStyle = foil;
  if (e) c.fillText("N° " + String(e.index + 1).padStart(2, "0") + " / 16", W - 73, 96);
  else gleam(c, W - 99, 85, 23, accent);
  c.letterSpacing = "0px";

  const start = story ? W / 2 : 74;
  c.textAlign = story ? "center" : "left";
  const codeY = story ? 319 : 326;
  c.font = "850 " + (story ? 236 : 139) + "px " + display;
  c.letterSpacing = story ? "-8px" : "-5px";
  const metal = c.createLinearGradient(0, codeY - (story ? 165 : 102), 0, codeY);
  metal.addColorStop(0, ivory);
  metal.addColorStop(0.52, "#f1fbff");
  metal.addColorStop(1, accent);
  const code = e?.code ?? String(o.year);
  fit(c, code, story ? 864 : 370);
  c.fillStyle = metal;
  c.shadowColor = base;
  c.shadowOffsetY = 6;
  c.shadowBlur = 16;
  c.fillText(code, start, codeY);
  c.shadowColor = "transparent";
  c.letterSpacing = "0px";
  c.font = "750 " + (story ? 74 : 51) + "px " + body;
  c.fillStyle = ivory;
  fit(c, s.title, story ? 900 : 362);
  c.fillText(s.title, start, story ? 418 : 400);
  if (s.figure) {
    const scale = (radius * (story ? 1.99 : 1.98)) / Math.max(s.figure.naturalWidth, s.figure.naturalHeight);
    const w = s.figure.naturalWidth * scale,
      h = s.figure.naturalHeight * scale;
    c.imageSmoothingQuality = "high";
    c.shadowColor = "#11123970";
    c.shadowBlur = 34;
    c.shadowOffsetY = 22;
    c.drawImage(s.figure, x - w / 2, y - h / 2, w, h);
    c.shadowColor = "transparent";
    c.shadowOffsetY = 0;
    c.shadowBlur = 0;
  } else {
    aura(c, x, y, radius * 0.92, light, 1);
    gleam(c, x, y, radius * 0.7, ivory);
    gleam(c, x + radius * 0.45, y - radius * 0.44, radius * 0.15, accent);
    gleam(c, x - radius * 0.4, y + radius * 0.42, radius * 0.14, ivory);
  }
  for (const [dx, dy, l] of [
    [-0.87, -0.57, 32],
    [0.81, 0.58, 25],
    [0.9, -0.32, 18],
    [-0.82, 0.68, 16],
  ]) {
    if (!story && dx < 0) continue;
    gleam(c, x + radius * dx, y + radius * dy, l, ivory);
  }
  if (s.memento) souvenirs(c, s.memento, story ? 540 : 740, story ? 1362 : 823, story, accent);
  c.textAlign = story ? "center" : "left";
  c.fillStyle = ivory;
  c.font = "550 " + (story ? 45 : 32) + "px " + body;
  fit(c, s.line, story ? 915 : 366);
  c.fillText(s.line, start, story ? (s.memento ? 1482 : 1455) : 476);
  const numY = story ? (s.memento ? 1636 : 1634) : 683;
  const numberFont = "750 " + (story ? 128 : 99) + "px " + display;
  const suffixFont = "600 " + (story ? 46 : 36) + "px " + body;
  const unit = s.suffix + (story ? (s.suffix ? " " : "") + s.unit : "");
  c.font = suffixFont;
  const unitW = c.measureText(unit).width;
  c.font = numberFont;
  fit(c, s.number, story ? 880 - unitW : 368 - unitW);
  const nw = c.measureText(s.number).width;
  const nx = story ? (W - nw - unitW - 20) / 2 : start;
  c.textAlign = "left";
  c.fillStyle = foil;
  c.fillText(s.number, nx, numY);
  c.fillStyle = ivory;
  c.font = suffixFont;
  c.fillText(unit, nx + nw + (s.suffix && !s.zh ? 3 : 16), numY - 4);
  if (!story) {
    c.font = "550 33px " + display;
    c.letterSpacing = "5px";
    const caption = s.unit.toUpperCase();
    fit(c, caption, 366);
    c.fillText(caption, start + 3, numY + 57);
    c.letterSpacing = "0px";
  }
  if (s.memento) {
    c.textAlign = story ? "center" : "left";
    c.fillStyle = "#fff1d5";
    c.font = "550 " + (story ? 38 : 31) + "px " + body;
    fit(c, s.memento.text, story ? 920 : 930);
    c.fillText(s.memento.text, start, story ? 1722 : 918);
  }
  c.textAlign = "left";
  c.fillStyle = foil;
  gleam(c, 91, H - 88, 22, accent);
  c.fillRect(133, H - 89, W - 486, 1.5);
  signature(c, W, H - 75);
}
