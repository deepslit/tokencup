import { Music2, Pause } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { cn } from "@/lib/cn";

const MUTED = "tokencup.wrapped.muted";
function musicOn() {
  try { return localStorage.getItem(MUTED) !== "1"; } catch { return true; }
}

/** One gapless loop per story. Remember an explicit opt-out locally. */
export function Soundtrack({ visible, intro }: { visible: boolean; intro: boolean }) {
  const { t } = useTranslation();
  const context = useRef<AudioContext | null>(null);
  const download = useRef<Promise<AudioBuffer> | null>(null);
  const offset = useRef(0);
  const [enabled, setEnabled] = useState(musicOn);
  const [failed, setFailed] = useState(false);

  useEffect(() => () => {
    void context.current?.close();
    context.current = null;
    download.current = null;
  }, []);

  function toggle() {
    const on = !enabled;
    try {
      if (on) localStorage.removeItem(MUTED);
      else localStorage.setItem(MUTED, "1");
    } catch { /* The switch still works if storage is disabled. */ }
    setFailed(false);
    setEnabled(on);
  }

  useEffect(() => {
    if (!visible || !enabled) {
      const ctx = context.current;
      if (ctx && ctx.state === "running") void ctx.suspend().catch(() => {});
      return;
    }
    let ctx: AudioContext;
    try {
      ctx = context.current ??= new AudioContext();
    } catch {
      setEnabled(false);
      setFailed(true);
      return;
    }

    // A direct link may open without user activation. Resume on the first
    // interaction with the cover if autoplay was blocked by the webview.
    const unlock = () => {
      if (ctx.state === "suspended") void ctx.resume().catch(() => {});
    };
    const detach = () => {
      window.removeEventListener("pointerdown", unlock);
      window.removeEventListener("keydown", unlock);
      window.removeEventListener("click", unlock);
    };
    if (ctx.state === "suspended") {
      window.addEventListener("pointerdown", unlock);
      window.addEventListener("keydown", unlock);
      window.addEventListener("click", unlock);
    }
    let active = true;
    let player: AudioBufferSourceNode | undefined;
    let start = 0;
    // The edit is 24 bars at 95 BPM. Loop the decoded samples on the
    // audio clock so decoder restarts and UI stalls cannot insert a gap.
    void Promise.resolve().then(async () => {
      if (!active) return;
      const buffer = download.current ??= fetch("/wrapped/night.mp3")
        .then((response) => response.arrayBuffer())
        .then((bytes) => ctx.decodeAudioData(bytes));
      const [audio] = await Promise.all([buffer, ctx.resume()]);
      detach();
      if (!active) return;
      const gain = ctx.createGain();
      player = ctx.createBufferSource();
      player.buffer = audio;
      player.loop = true;
      player.connect(gain).connect(ctx.destination);
      start = ctx.currentTime;
      gain.gain.setValueAtTime(0, start);
      gain.gain.linearRampToValueAtTime(0.42, start + 0.6);
      player.start(start, offset.current);
    }).catch(() => {
      if (!active) return;
      download.current = null;
      setEnabled(false);
      setFailed(true);
    });
    return () => {
      active = false;
      detach();
      if (player?.buffer) {
        offset.current = (offset.current + ctx.currentTime - start) % player.buffer.duration;
        player.stop();
        player.disconnect();
      }
    };
  }, [enabled, visible]);

  const label = t(failed ? "wrapped.v2.music.error" : enabled ? "wrapped.v2.music.off" : "wrapped.v2.music.on");
  return (
    <button type="button" aria-label={label} title={label} aria-pressed={enabled}
        onClick={toggle}
        className={cn("flex h-9 shrink-0 items-center justify-center gap-2 rounded-full text-[13px] hover:bg-white/25",
          intro ? "px-3.5" : "w-9", enabled ? "bg-white/25 text-white" : "bg-white/10 text-white/85", failed && "text-[#ffb3b3]")}>
        {enabled ? <Pause size={16} /> : <Music2 size={16} />}
        {intro && <span className="hidden sm:inline">{label}</span>}
    </button>
  );
}
