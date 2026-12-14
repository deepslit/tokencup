import type { AppSettings, DeviceInfo, PairingCode, SyncSettings } from "@tokencup/contract";
import { Check, ChevronDown, Fingerprint, Link2, MonitorSmartphone, Plus, RefreshCw, ShieldCheck, TriangleAlert, X } from "lucide-react";
import { useEffect, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { Card, CardHeader } from "@/components/ui/Card";
import { DeviceIcon } from "@/components/ui/DeviceFilter";
import { Field, TextField, Toggle } from "@/components/ui/form";
import { LiveDot } from "@/components/ui/misc";
import { pairDevice, pairing, useSettingsStatus, useDeviceActions, useDevices } from "@/data/queries";
import { useWindowActive } from "@/hooks";
import { cn } from "@/lib/cn";
import { localDevice, pairedDevices, traffic } from "@/lib/devices";
import { relative } from "@/lib/format";

type P = { s: AppSettings; update: (p: Partial<AppSettings>) => void; index: number };

/** `AppSettings.sync` absent = off with the defaults the user approved (MULTI-DEVICE.md "Decisions"). */
const DEFAULT_SYNC: SyncSettings = { enabled: false, deviceName: null, shareProjectNames: true, widgetAllDevices: true, allowAnyNetwork: false, manualAddresses: [] };

/**
 * 设置 → 多设备同步 (docs/design/MULTI-DEVICE.md §7): master switch, this device (name, fingerprint),
 * paired devices, discovered devices with 配对, pairing both ways (show a code / enter one), manual
 * address, and the three options. No timers except the pairing-code countdown while it is on screen.
 */
export function DeviceSyncSettings({ s, update, index }: P) {
  const { t } = useTranslation();
  const sync = { ...DEFAULT_SYNC, ...s.sync };
  const set = (p: Partial<SyncSettings>) => update({ sync: { ...sync, ...p } });
  const devices = useDevices();
  const list = devices.data ?? [];
  const me = localDevice(list);
  const paired = pairedDevices(list);
  const found = list.filter((d) => d.link === "discovered");
  const [flash, setFlash] = useFlash();

  return (
    <Card index={index} id="devices">
      <CardHeader title={t("devices.title")} extra={<Toggle checked={sync.enabled} onChange={(v) => set({ enabled: v })} label={t("devices.enable")} />} />
      {!sync.enabled ? (
        <SyncOff onEnable={() => set({ enabled: true })} />
      ) : (
        <>
          <p className="-mt-1 mb-2 text-[12px] leading-relaxed text-ink-3">{t("devices.desc")}</p>
          <Field label={t("devices.thisName")} desc={t("devices.thisNameDesc")}>
            <NameField value={sync.deviceName ?? ""} placeholder={me?.name ?? ""} onCommit={(v) => set({ deviceName: v || null })} />
          </Field>
          <Field label={t("devices.fingerprint")} desc={t("devices.fingerprintDesc")}>
            <FingerprintText value={me?.fingerprint} />
          </Field>

          {flash && (
            <p className="pl-enter mt-3 flex items-center gap-1.5 rounded-full bg-[color-mix(in_oklab,var(--good)_14%,transparent)] px-3 py-1.5 text-[12.5px] text-good">
              <Check size={13} /> {flash}
            </p>
          )}

          <Group title={t("devices.paired")}>
            {paired.length ? (
              paired.map((d) => <PairedRow key={d.id} d={d} />)
            ) : (
              <li className="px-1 py-2 text-[12.5px] text-ink-3">{t("devices.noneYet")}</li>
            )}
          </Group>

          <Group title={t("devices.discovered")}>
            {found.length ? (
              found.map((d) => <DiscoveredRow key={d.id} d={d} onPaired={(x) => setFlash(t("devices.pairedOk", { name: x.name }))} />)
            ) : (
              <li className="px-1 py-2 text-[12px] leading-relaxed text-ink-3">{t("devices.noDiscovered")}</li>
            )}
          </Group>

          <ShowCode
            me={me}
            paired={paired}
            listener={JSON.stringify([sync.deviceName ?? null, sync.allowAnyNetwork, sync.manualAddresses])}
            onPaired={(x) => setFlash(t("devices.pairedOk", { name: x.name }))}
          />
          <ManualAddress list={sync.manualAddresses} onSaved={(a) => set({ manualAddresses: [...new Set([...sync.manualAddresses, a])] })} onRemove={(a) => set({ manualAddresses: sync.manualAddresses.filter((x) => x !== a) })} />

          <div className="mt-2">
            <Field label={t("devices.shareNames")} desc={t("devices.shareNamesDesc")}>
              <Toggle checked={sync.shareProjectNames} onChange={(v) => set({ shareProjectNames: v })} label={t("devices.shareNames")} />
            </Field>
            <Field label={t("devices.widgetAll")} desc={t("devices.widgetAllDesc")}>
              <Toggle checked={sync.widgetAllDevices} onChange={(v) => set({ widgetAllDevices: v })} label={t("devices.widgetAll")} />
            </Field>
          </div>
          <Advanced>
            <Field label={t("devices.anyNetwork")} desc={t("devices.anyNetworkDesc")}>
              <Toggle checked={sync.allowAnyNetwork} onChange={(v) => set({ allowAnyNetwork: v })} label={t("devices.anyNetwork")} />
            </Field>
          </Advanced>
        </>
      )}
    </Card>
  );
}

/** Off: one line on what it does, the firewall note, the switch. */
function SyncOff({ onEnable }: { onEnable: () => void }) {
  const { t } = useTranslation();
  return (
    <div className="sunken flex flex-col items-start gap-3 rounded-[22px] p-4">
      <div className="flex items-start gap-3">
        <span className="pl-empty-icon shrink-0">
          <MonitorSmartphone size={16} />
        </span>
        <p className="text-[13px] leading-relaxed text-ink-2">{t("devices.emptyLine")}</p>
      </div>
      <p className="flex items-start gap-2 text-[12px] leading-relaxed text-ink-3">
        <ShieldCheck size={14} className="mt-0.5 shrink-0" />
        {t("devices.firewallNote")}
      </p>
      <button type="button" onClick={onEnable} className="inline-flex h-9 items-center gap-1.5 rounded-full bg-capsule px-4 text-[12.5px] text-on-ink shadow-pill active:scale-[0.97]">
        <Link2 size={13} /> {t("devices.enable")}
      </button>
    </div>
  );
}

function Group({ title, children }: { title: string; children: ReactNode }) {
  return (
    <section className="mt-4">
      <div className="hud mb-1.5 px-1">{title}</div>
      <ul className="flex flex-col gap-1.5">{children}</ul>
    </section>
  );
}

function FingerprintText({ value, className }: { value: string | null | undefined; className?: string }) {
  return (
    <span className={cn("inline-flex items-center gap-1.5 font-mono text-[12.5px] tracking-wide text-ink select-text", className)}>
      <Fingerprint size={14} className="text-ink-3" />
      {value ?? "—"}
    </span>
  );
}

function NameField({ value, placeholder, onCommit }: { value: string; placeholder: string; onCommit: (v: string) => void }) {
  const [text, setText] = useState(value);
  useEffect(() => setText(value), [value]);
  return (
    <TextField
      className="w-[200px]"
      value={text}
      placeholder={placeholder}
      maxLength={40}
      onChange={(e) => setText(e.target.value)}
      onBlur={() => text.trim() !== value && onCommit(text.trim())}
      onKeyDown={(e) => {
        if (e.nativeEvent.isComposing) return;
        if (e.key === "Enter") e.currentTarget.blur();
        if (e.key === "Escape") { e.preventDefault(); setText(value); }
      }}
    />
  );
}

/** Only display recognized diagnostics from the listener, translated for the active UI. */
const attempts = /^配对码不正确（还可再试 ([0-9]) 次）$/;
const messageOf = (error: unknown) => error instanceof Error ? error.message : typeof error === "string" ? error : "";
const known = new Map([
  ["配对码不正确", "devices.wrongCode"],
  ["配对失败次数过多，请 10 分钟后再试", "devices.pairLocked"],
  ["对方未开启配对或配对码已过期", "devices.peerClosed"],
  ["版本不兼容", "devices.incompatible"],
  ["该地址不在允许的网络内", "devices.networkDenied"],
  ["设备连接超时", "devices.timedOut"],
  ["对方未开启同步", "devices.peerOffline"],
  ["本机未开启同步", "devices.localOffline"],
  ["找不到该设备", "devices.peerMissing"],
  ["设备正忙，请稍后再试", "devices.deviceBusy"],
]);
function pairingFailure(error: unknown) {
  const message = messageOf(error);
  return attempts.test(message) || known.has(message) ? message : "";
}
function DeviceProblem({ error, fallback }: { error: unknown; fallback: string }) {
  const { t } = useTranslation();
  const message = messageOf(error);
  const wrong = message.match(attempts);
  return <>{wrong ? t("devices.codeAttempts", { n: wrong[1] }) : t(known.get(message) ?? fallback)}</>;
}

/** A paired device: online dot, last sync, traffic, overlap / error notes, unpair with an inline confirm. */
function PairedRow({ d }: { d: DeviceInfo }) {
  const { t } = useTranslation();
  const { unpair } = useDeviceActions();
  const [confirm, setConfirm] = useState(false);
  return (
    <li className="sunken rounded-[20px] p-3">
      <div className="flex items-center gap-3">
        <DeviceBadge d={d} />
        <div className="min-w-0 flex-1">
          <div className="flex items-center gap-2 text-[13.5px] text-ink">
            <span className="truncate">{d.name}</span>
            <span className="inline-flex items-center gap-1.5 text-[11.5px] text-ink-3">
              <LiveDot active={d.online} />
              {d.online ? t("devices.online") : t("devices.offline")}
            </span>
          </div>
          <div className="num mt-0.5 flex flex-wrap gap-x-2 text-[11.5px] leading-relaxed text-ink-3">
            <span>{d.lastSyncMs ? t("devices.lastSync", { time: relative(d.lastSyncMs) }) : t("devices.neverSynced")}</span>
            <span>{t("devices.traffic", { sent: traffic(d.bytesSent), received: traffic(d.bytesReceived) })}</span>
            {d.address && <span className="text-ink-4">{d.address}</span>}
          </div>
        </div>
        {!confirm && (
          <button type="button" onClick={() => setConfirm(true)} className="inline-flex h-8 shrink-0 items-center rounded-full px-3 text-[12px] text-ink-3 hover:bg-accent-soft hover:text-bad">
            {t("devices.unpair")}
          </button>
        )}
      </div>
      {!!d.overlappingSessions && (
        <p className="mt-2 flex items-start gap-1.5 text-[11.5px] leading-relaxed text-warn">
          <TriangleAlert size={13} className="mt-px shrink-0" />
          {t("devices.overlap", { count: d.overlappingSessions })}
        </p>
      )}
      {d.lastError && (
        <p className="mt-1.5 flex items-start gap-1.5 text-[11.5px] leading-relaxed text-bad">
          <TriangleAlert size={13} className="mt-px shrink-0" />
          <DeviceProblem error={d.lastError} fallback="devices.syncFailed" />
        </p>
      )}
      {unpair.isError && <p role="alert" className="mt-2 text-[12px] text-bad"><DeviceProblem error={unpair.error} fallback="devices.unpairFailed" /></p>}
      {confirm && (
        <div className="pl-enter mt-2.5 flex flex-wrap items-center gap-2 rounded-[16px] bg-accent-soft px-3 py-2">
          <span className="min-w-0 flex-1 text-[12px] leading-relaxed text-ink-2">{t("devices.unpairConfirm", { name: d.name })}</span>
          <button type="button" disabled={unpair.isPending} onClick={() => { unpair.reset(); setConfirm(false); }} className="inline-flex h-8 items-center rounded-full px-3 text-[12px] text-ink-2 hover:text-ink">
            {t("devices.keep")}
          </button>
          <button
            type="button"
            disabled={unpair.isPending}
            onClick={() => unpair.mutate(d.id, { onSuccess: () => setConfirm(false) })}
            className="inline-flex h-8 items-center rounded-full bg-[#b12836] px-3 text-[12px] text-white shadow-pill active:scale-[0.97] disabled:opacity-60"
          >
            {t("devices.unpair")}
          </button>
        </div>
      )}
    </li>
  );
}

function DeviceBadge({ d }: { d: Pick<DeviceInfo, "kind"> }) {
  return (
    <span className="flex size-9 shrink-0 items-center justify-center rounded-full bg-surface-strong text-ink-2 shadow-pill">
      <DeviceIcon kind={d.kind} size={16} />
    </span>
  );
}

/** A discovered device with 配对 → enter the code shown on it; its fingerprint is shown for the visual check. */
function DiscoveredRow({ d, onPaired }: { d: DeviceInfo; onPaired: (d: DeviceInfo) => void }) {
  const { t } = useTranslation();
  const [open, setOpen] = useState(false);
  const [code, setCode] = useState("");
  const [busy, setBusy] = useState(false);
  const [failure, setFailure] = useState<string | null>(null);
  const pending = useRef(false);
  const close = () => {
    setOpen(false);
    setCode("");
    setFailure(null);
  };
  useLayoutEffect(() => close, []);
  const submit = () => {
    if (pending.current || code.length !== 6) return;
    pending.current = true;
    setBusy(true);
    setFailure(null);
    setCode("");
    void pairDevice(d.id, code).then(
      (peer) => { close(); onPaired(peer); },
      (error) => setFailure(pairingFailure(error)),
    ).finally(() => {
      pending.current = false;
      setBusy(false);
    });
  };
  return (
    <li className={cn("rounded-[20px] p-3", open ? "glass-strong" : "sunken")}>
      <div className="flex items-center gap-3">
        <DeviceBadge d={d} />
        <div className="min-w-0 flex-1">
          <div className="truncate text-[13.5px] text-ink">{d.name}</div>
          <div className="truncate text-[11.5px] text-ink-3">
            {t(`devices.kind.${d.kind}`)}
            {d.address && <span className="text-ink-4"> · {d.address}</span>}
          </div>
        </div>
        {!open && (
          <button type="button" disabled={busy} onClick={() => setOpen(true)} className="inline-flex h-8 shrink-0 items-center gap-1 rounded-full bg-capsule px-3.5 text-[12px] text-on-ink shadow-pill active:scale-[0.97]">
            <Link2 size={12} /> {t("devices.pair")}
          </button>
        )}
      </div>
      {open && (
        <div className="pl-enter mt-3 flex flex-col gap-3 border-t border-hairline-2 pt-3">
          <div>
            <div className="text-[12.5px] text-ink">{t("devices.enterCode", { name: d.name })}</div>
            <div className="mt-0.5 text-[11.5px] text-ink-3">{t("devices.enterCodeHint", { name: d.name })}</div>
          </div>
          <CodeInput value={code} disabled={busy} onChange={(v) => { setCode(v); setFailure(null); }} onEnter={submit} error={failure !== null} />
          <div className="rounded-[16px] bg-surface-strong px-3 py-2 shadow-pill">
            <div className="text-[11.5px] text-ink-3">{t("devices.checkTheirFp", { name: d.name })}</div>
            <FingerprintText value={d.fingerprint} className="mt-1 text-[14px]" />
          </div>
          {failure !== null && <p role="alert" className="text-[12px] text-bad"><DeviceProblem error={failure} fallback="devices.pairFailed" /></p>}
          <div className="flex items-center justify-end gap-2">
            <button type="button" disabled={busy} onClick={close} className="inline-flex h-8 items-center rounded-full px-3 text-[12px] text-ink-2 hover:text-ink">
              {t("common.cancel")}
            </button>
            <button
              type="button"
              disabled={code.length !== 6 || busy}
              onClick={submit}
              className="inline-flex h-8 items-center gap-1 rounded-full bg-capsule px-3.5 text-[12px] text-on-ink shadow-pill active:scale-[0.97] disabled:opacity-45"
            >
              {busy ? t("devices.pairing") : t("devices.confirmPair")}
            </button>
          </div>
        </div>
      )}
    </li>
  );
}

/** Six digits, one field (paste-friendly), shown with wide spacing. */
function CodeInput({ value, onChange, onEnter, error, disabled }: { value: string; disabled: boolean; onChange: (v: string) => void; onEnter: () => void; error?: boolean }) {
  const { t } = useTranslation();
  const ref = useRef<HTMLInputElement>(null);
  useEffect(() => ref.current?.focus(), []);
  return (
    <input
      ref={ref}
      value={value}
      inputMode="numeric"
      autoComplete="one-time-code"
      disabled={disabled}
      maxLength={16}
      placeholder="······"
      aria-label={t("devices.codeLabel")}
      aria-invalid={error || undefined}
      onChange={(e) => onChange(e.target.value.replace(/\D/g, "").slice(0, 6))}
      onKeyDown={(e) => !e.nativeEvent.isComposing && e.key === "Enter" && onEnter()}
      className={cn(
        "sunken num h-12 w-[208px] rounded-[16px] px-4 text-center font-mono text-[24px] tracking-[0.42em] text-ink outline-none placeholder:text-ink-4 focus:ring-2 focus:ring-[var(--accent-soft)]",
        error && "ring-2 ring-[color-mix(in_oklab,var(--bad)_55%,transparent)]",
      )}
    />
  );
}

/**
 * This device shows a code (big 6 digits, countdown, cancel) and its own fingerprint. When a new paired
 * device shows up while the code is open (`devices://changed`), pairing succeeded: close and say so.
 */
function ShowCode({ me, paired, listener, onPaired }: { me: DeviceInfo | undefined; paired: DeviceInfo[]; listener: string; onPaired: (d: DeviceInfo) => void }) {
  const { t } = useTranslation();
  const [code, setCode] = useState<PairingCode | null>(null);
  const [renewed, setRenewed] = useState(false);
  const [busy, setBusy] = useState(false);
  const [problem, setProblem] = useState<"issue" | "withdraw" | null>(null);
  const before = useRef<Set<string>>(new Set());
  const issuedFor = useRef(listener);
  const revision = useRef(0);
  const pending = useRef(false);
  const requested = useRef(false);
  const issue = (renewal: boolean) => {
    if (pending.current) return;
    const id = ++revision.current;
    pending.current = true;
    requested.current = true;
    setBusy(true);
    setProblem(null);
    before.current = new Set(paired.map((d) => d.id));
    const finish = (result: PairingCode | null) => {
      if (id !== revision.current) return;
      pending.current = false;
      setBusy(false);
      setCode(result);
      if (!result) {
        setProblem("issue");
        return;
      }
      issuedFor.current = listener;
      setRenewed(renewal);
    };
    void pairing.issue().then(finish, () => finish(null));
  };
  const open = () => issue(false);
  const close = () => {
    const id = ++revision.current;
    pending.current = false;
    setBusy(false);
    setCode(null);
    setProblem(null);
    if (!requested.current) return;
    requested.current = false;
    void pairing.revoke().catch(() => {
      if (id === revision.current) setProblem("withdraw");
    });
  };
  // A saved listener change invalidates its previous code. Repeat after a late result too.
  const { saving } = useSettingsStatus();
  useEffect(() => {
    if (code && !saving && !busy && listener !== issuedFor.current) issue(true);
  }, [code, saving, listener, busy]); // eslint-disable-line react-hooks/exhaustive-deps
  useEffect(() => {
    if (!code) return;
    const fresh = paired.find((d) => !before.current.has(d.id));
    if (fresh) {
      requested.current = false;
      setCode(null);
      onPaired(fresh);
    }
  }, [code, paired, onPaired]);
  // React Activity also disconnects layout effects while a page is kept hidden.
  // Invalidate the in-flight callback before scheduling revocation on the shared listener.
  useLayoutEffect(() => close, []); // eslint-disable-line react-hooks/exhaustive-deps

  return (
    <section className="mt-4">
      <div className="hud mb-1.5 px-1">{t("devices.showCode")}</div>
      {!code ? (
        <div className="sunken flex flex-wrap items-center gap-3 rounded-[20px] p-3 pl-4">
          <span className="min-w-0 flex-1 text-[12px] leading-relaxed text-ink-3">{t("devices.showCodeDesc")}</span>
          <button
            type="button"
            onClick={open}
            disabled={busy || saving}
            className="glass-strong inline-flex h-8 items-center gap-1 rounded-full px-3.5 text-[12px] text-ink-2 hover:text-ink disabled:opacity-60"
          >
            {t(busy ? "devices.generating" : "devices.getCode")}
          </button>
        </div>
      ) : (
        <CodeCard code={code} renewed={renewed} fingerprint={me?.fingerprint} onCancel={close} onRegenerate={open} />
      )}
      {problem && <p role="alert" className="mt-1.5 px-1 text-[12px] text-bad">{t(problem === "issue" ? "devices.issueFailed" : "devices.withdrawFailed")}</p>}
    </section>
  );
}

function CodeCard({ code, renewed, fingerprint, onCancel, onRegenerate }: { code: PairingCode; renewed: boolean; fingerprint: string | null | undefined; onCancel: () => void; onRegenerate: () => void }) {
  const { t } = useTranslation();
  const left = useCountdown(code.expiresMs);
  const expired = left <= 0;
  const mm = Math.floor(left / 60_000);
  const ss = String(Math.floor((left % 60_000) / 1000)).padStart(2, "0");
  return (
    <div className="pl-enter glass-strong flex flex-col items-center gap-3 rounded-[22px] px-4 py-5 text-center">
      <div className="text-[12.5px] text-ink-2">{t("devices.codeTitle")}</div>
      <div className={cn("num font-mono text-[44px] leading-none font-light tracking-[0.18em] text-ink select-text", expired && "text-ink-4 line-through")}>
        {code.code.slice(0, 3)}
        <span className="inline-block w-[0.5em]" />
        {code.code.slice(3)}
      </div>
      <div className={cn("num text-[12px]", expired ? "text-bad" : "text-ink-3")}>{expired ? t("devices.codeExpired") : t("devices.codeExpires", { time: `${mm}:${ss}` })}</div>
      {renewed && !expired && (
        <div key={code.expiresMs} className="pl-enter inline-flex items-center gap-1 rounded-full bg-accent-soft px-2.5 py-0.5 text-[11.5px] text-accent">
          <RefreshCw size={11} /> {t("devices.codeRenewed")}
        </div>
      )}
      <div className="w-full max-w-[22rem] rounded-[16px] bg-surface-strong px-3 py-2 shadow-pill">
        <div className="text-[11.5px] leading-relaxed text-ink-3">{t("devices.checkOurFp")}</div>
        <FingerprintText value={fingerprint} className="mt-1 text-[14px]" />
      </div>
      <div className="flex items-center gap-2">
        <button type="button" onClick={onCancel} className="inline-flex h-8 items-center rounded-full px-3 text-[12px] text-ink-2 hover:text-ink">
          {t("common.cancel")}
        </button>
        {expired && (
          <button type="button" onClick={onRegenerate} className="inline-flex h-8 items-center rounded-full bg-capsule px-3.5 text-[12px] text-on-ink shadow-pill active:scale-[0.97]">
            {t("devices.regenerate")}
          </button>
        )}
      </div>
    </div>
  );
}

/** Milliseconds left; ticks once a second only while the code is on screen, the window visible and time remains. */
function useCountdown(until: number): number {
  const active = useWindowActive();
  const [now, setNow] = useState(() => Date.now());
  const done = now >= until;
  useEffect(() => {
    if (!active || done) return;
    setNow(Date.now());
    const id = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(id);
  }, [active, done, until]);
  return Math.max(0, until - now);
}

/** 手动添加地址: probe a host name / host:port, then keep it in `sync.manualAddresses` so the backend retries it. */
function ManualAddress({ list, onSaved, onRemove }: { list: string[]; onSaved: (a: string) => void; onRemove: (a: string) => void }) {
  const { t } = useTranslation();
  const { addAddress } = useDeviceActions();
  const [text, setText] = useState("");
  const add = () => {
    const a = text.trim();
    if (!a || addAddress.isPending) return;
    addAddress.mutate(a, {
      onSuccess: () => {
        onSaved(a);
        setText("");
      },
    });
  };
  return (
    <section className="mt-4">
      <div className="hud mb-1.5 px-1">{t("devices.manual")}</div>
      <p className="mb-2 px-1 text-[12px] leading-relaxed text-ink-3">{t("devices.manualDesc")}</p>
      <div className="flex flex-wrap items-center gap-2">
        <TextField
          className="w-[260px]"
          value={text}
          disabled={addAddress.isPending}
          aria-label={t("devices.manual")}
          placeholder={t("devices.manualPlaceholder")}
          onChange={(e) => {
            setText(e.target.value);
            if (addAddress.error) addAddress.reset();
          }}
          onKeyDown={(e) => !e.nativeEvent.isComposing && e.key === "Enter" && add()}
        />
        <button
          type="button"
          onClick={add}
          disabled={!text.trim() || addAddress.isPending}
          className="inline-flex h-9 items-center gap-1 rounded-full px-3 text-[12.5px] text-ink-2 hover:bg-[var(--hairline-2)] hover:text-ink disabled:opacity-45"
        >
          <Plus size={14} /> {addAddress.isPending ? "…" : t("devices.add")}
        </button>
      </div>
      <p className="mt-1.5 px-1 text-[11.5px] text-ink-4">{t("devices.manualHint")}</p>
      {addAddress.error && <p className="mt-1 px-1 text-[12px] text-bad"><DeviceProblem error={addAddress.error} fallback="devices.addFailed" /></p>}
      {list.length > 0 && (
        <div className="mt-2 flex flex-wrap gap-1.5">
          {list.map((a) => (
            <span key={a} className="inline-flex h-7 items-center gap-1 rounded-full bg-surface-strong pr-1 pl-2.5 font-mono text-[11.5px] text-ink shadow-pill">
              {a}
              <button type="button" aria-label={t("devices.removeAddress")} title={t("devices.removeAddress")} onClick={() => onRemove(a)} className="flex size-5 items-center justify-center rounded-full text-ink-4 hover:text-bad">
                <X size={11} />
              </button>
            </span>
          ))}
        </div>
      )}
    </section>
  );
}

function Advanced({ children }: { children: ReactNode }) {
  const { t } = useTranslation();
  const [open, setOpen] = useState(false);
  return (
    <div className="mt-2 border-t border-hairline-2 pt-3">
      <button type="button" onClick={() => setOpen((x) => !x)} aria-expanded={open} className="inline-flex items-center gap-1.5 text-[12.5px] text-ink-2 hover:text-ink">
        <ChevronDown size={14} className={cn("transition-transform", open && "rotate-180")} />
        {t("devices.advanced")}
      </button>
      {open && <div className="pl-enter">{children}</div>}
    </div>
  );
}

/** A success line that clears itself once (one timeout, no loop). */
function useFlash(): [string | null, (s: string) => void] {
  const [msg, setMsg] = useState<string | null>(null);
  useEffect(() => {
    if (!msg) return;
    const id = setTimeout(() => setMsg(null), 5000);
    return () => clearTimeout(id);
  }, [msg]);
  return [msg, setMsg];
}
