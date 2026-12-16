import { useQuery, useQueryClient } from "@tanstack/react-query";
import type { AppSettings, UpdateError, UpdateStatus } from "@tokencup/contract";
import { ArrowDownToLine, ExternalLink } from "lucide-react";
import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { Card, CardHeader } from "@/components/ui/Card";
import { Field, Toggle } from "@/components/ui/form";
import { Modal } from "@/components/ui/Modal";
import { source } from "@/data/source";

const key = ["update-status"] as const;
const primary = "rounded-full bg-capsule px-4 py-2 text-[13px] text-on-ink shadow-pill disabled:opacity-50";
const secondary = "rounded-full px-3 py-2 text-[13px] hover:bg-hairline disabled:opacity-50";
const busy = (s: UpdateStatus) => ["checking", "downloading", "installing"].includes(s.state);
function errorKey(e: unknown): UpdateError {
  return e === "network" || e === "signature" || e === "busy" || e === "install" ? e : "invalid";
}

function useStatus() {
  // The rail subscribes before the initial read so it cannot miss a change.
  return useQuery<UpdateStatus>({ queryKey: key, enabled: false, staleTime: Infinity });
}

export function UpdateEntry() {
  const { t } = useTranslation();
  const client = useQueryClient();
  const { data } = useStatus();
  // A boolean, not the version: when a newer release replaces the offer, the
  // open dialog switches to it instead of closing.
  const [open, setOpen] = useState(false);
  useEffect(() => {
    let dead = false;
    const read = () => {
      if (!dead) void client.fetchQuery({ queryKey: key, queryFn: () => source().getUpdateStatus(), retry: false }).catch(() => {});
    };
    const off = source().onUpdateChanged((status) => {
      if (dead) return;
      void client.cancelQueries({ queryKey: key });
      client.setQueryData(key, status);
    });
    void off.then(read, read);
    return () => { dead = true; void off.then((stop) => stop(), () => {}); };
  }, [client]);
  if (!data?.version || data.skipped) return null;
  const label = t("updates.version", { version: data.version });
  return <>
    <button type="button" aria-label={label} title={label} aria-haspopup="dialog" onClick={() => setOpen(true)}
      className="tc-navigation-link group relative flex w-full items-center gap-3 bg-white/10 text-[13px] font-medium text-[#97edcb] hover:bg-white/15">
      <ArrowDownToLine size={18} aria-hidden />
      <span className="tc-rail-label">{t("updates.entry")}</span>
      <span aria-hidden className="tc-nav-hint">{label}</span>
    </button>
    {open && <UpdateDialog status={data} close={() => setOpen(false)} />}
  </>;
}

function UpdateDialog({ status, close }: { status: UpdateStatus; close: () => void }) {
  const { t, i18n } = useTranslation();
  const [error, fail] = useState<UpdateError>();
  const [newer, setNewer] = useState<string>();
  const { version, notes, state, progress, canInstall } = status;
  if (!version) return null;
  const body = notes?.[i18n.language.startsWith("zh") ? "zh-CN" : "en"] ?? notes?.en ?? notes?.["zh-CN"];
  const problem = error ?? status.error;
  return <Modal labelledBy="update-title" onClose={close} className="w-[480px]">
    <div className="flex max-h-[calc(100dvh-44px)] flex-col gap-4 overflow-auto p-6">
      <h2 id="update-title" className="text-xl font-semibold">{t("updates.version", { version })}</h2>
      {body && <section>
        <h3 className="mb-2 text-sm font-medium">{t("updates.notes")}</h3>
        <div className="max-h-[38vh] overflow-auto whitespace-pre-wrap break-words text-sm leading-relaxed text-ink-2" tabIndex={0}>
          {body.split(/\n\s*\n/).map((block, i) => {
            const rows = block.split("\n");
            return rows.every((line) => /^[-*] /.test(line))
              ? <ul key={i} className="mb-2 list-disc space-y-1 pl-5">{rows.map((line, j) => <li key={j}>{line.slice(2)}</li>)}</ul>
              : <p key={i} className="mb-2">{block}</p>;
          })}
        </div>
      </section>}
      {canInstall && <p className="text-xs text-ink-3">{t("updates.restart")}</p>}
      <Feedback status={status} error={problem} notice={newer === version ? t("updates.newer", { version }) : undefined} />
      {state === "downloading" && progress != null &&
        <div role="progressbar" aria-label={t("updates.downloading")} aria-valuemin={0} aria-valuemax={100} aria-valuenow={Math.round(progress * 100)}
          className="h-1.5 shrink-0 overflow-hidden rounded-full bg-[var(--ring-track)]">
          <div className="pl-bar-fill h-full origin-left rounded-full bg-accent" style={{ transform: `scaleX(${progress})` }} />
        </div>}
      <div className="flex flex-wrap items-center justify-end gap-3">
        <button className={secondary + " mr-auto text-ink-3"} disabled={busy(status)}
          onClick={() => void source().skipUpdate({ version }).then(close, (e) => fail(errorKey(e)))}>{t("updates.skip")}</button>
        <button className={secondary} data-initial-focus onClick={close}>{t("updates.later")}</button>
        <button className={primary} disabled={busy(status)} onClick={() => {
          fail(undefined);
          setNewer(undefined);
          if (canInstall) void source().installUpdate({ version }).then(close, (e) => {
            if (errorKey(e) !== "invalid") return fail(errorKey(e));
            // The offer went stale: a newer release replaced it on the update
            // site. Check again so the dialog shows that release instead.
            void source().checkForUpdate().then(
              (st) => st.version && st.version !== version ? setNewer(st.version) : fail("invalid"),
              (again) => fail(errorKey(again)));
          });
          else void source().openReleasePage().catch(() => fail("install"));
        }}>{t(canInstall ? "updates.now" : "updates.open")}</button>
      </div>
    </div>
  </Modal>;
}

function Feedback({ status, error, notice }: { status: UpdateStatus; error?: UpdateError | null; notice?: string }) {
  const { t } = useTranslation();
  const { state, progress } = status;
  return <div role="status" className="text-[13px] text-ink-2">
    {busy(status) ? t(`updates.${state}`) : error ? t(`updates.${error}`) : notice ??
      (state === "idle" && status.checkedMs ? t("updates.latest") : null)}
    {state === "downloading" && progress != null && " " + Math.round(progress * 100) + "%"}
  </div>;
}

export function UpdateSettings({ s, update }: { s: AppSettings; update: (patch: Partial<AppSettings>) => void }) {
  const { t, i18n } = useTranslation();
  const { data, isError } = useStatus();
  const [open, setOpen] = useState(false);
  const [manual, setManual] = useState<string>();
  const [error, fail] = useState<UpdateError>();
  const off = data?.state === "unavailable";
  return <Card id="updates">
    <CardHeader title={t("updates.title")} />
    <Field label={t("updates.current")} desc={"Tokencup " + (data?.currentVersion ?? "…")}>
      <button className={secondary + " flex items-center gap-2"} onClick={() => void source().openReleasePage().catch(() => fail("install"))}>
        {t("updates.releases")} <ExternalLink size={14} aria-hidden />
      </button>
    </Field>
    {off ? <p className="py-4 text-sm text-ink-2">{t("updates.unavailable")}</p> : <>
      <Field label={t("updates.last")} desc={data?.checkedMs ? new Date(data.checkedMs).toLocaleString(i18n.language) : t("updates.never")}>
        <button className={primary} disabled={!data || busy(data)} onClick={() => {
          fail(undefined);
          setManual(undefined);
          void source().checkForUpdate().then((st) => setManual(st.version ?? undefined), (e) => fail(errorKey(e)));
        }}>{t("updates.check")}</button>
      </Field>
      <Field label={t("updates.daily")} desc={t("updates.privacy")}>
        <Toggle label={t("updates.daily")} checked={s.updateCheck !== false} onChange={(updateCheck) => update({ updateCheck })} />
      </Field>
      {data?.version && (!data.skipped || manual === data.version) && <Field label={t("updates.version", { version: data.version })}>
        <button className={primary} aria-haspopup="dialog" onClick={() => setOpen(true)}>{t("updates.view")}</button>
      </Field>}
    </>}
    {isError && <p role="alert">{t("updates.invalid")}</p>}
    {data && <Feedback status={data} error={error ?? data.error} />}
    {open && data?.version && <UpdateDialog status={data} close={() => { setOpen(false); setManual(undefined); }} />}
  </Card>;
}
