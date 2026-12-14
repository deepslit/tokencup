import i18n from "i18next";
import { retry } from "@/lib/retry";
import { initReactI18next } from "react-i18next";

type Lang = "zh-CN" | "en";
const norm = (l: string | null | undefined): Lang => (l?.startsWith("en") ? "en" : "zh-CN");
/** One language per chunk: a window holds only its own strings; the other loads when the user switches. */
const load = (l: Lang) => retry(() => (l === "en" ? import("./en") : import("./zh-CN")).then((m) => m.default));

const saved = (() => {
  try {
    return localStorage.getItem("tokencup.lang");
  } catch {
    return null;
  }
})();
// Before the first choice the app follows the system language, as the backend does (language.rs).
const first = norm(saved ?? (navigator.language.toLowerCase().startsWith("zh") ? "zh-CN" : "en"));
document.documentElement.lang = first;

/** Resolves once the window's language is loaded; main.tsx awaits it together with the data source. */
export const i18nReady: Promise<unknown> = load(first).then((dict) =>
  i18n.use(initReactI18next).init({
    resources: { [first]: { translation: dict } },
    lng: first,
    fallbackLng: first,
    interpolation: { escapeValue: false },
    returnNull: false,
  }),
);

// Wrapped also adds strings under "translation", even for the inactive language.
// Track complete dictionaries separately so a partial bundle never satisfies a switch.
const loaded = new Set<Lang>([first]);
let requested = first;
let failure: Lang | null = null;
const listeners = new Set<() => void>();
export const languageFailure = {
  subscribe(fn: () => void) {
    listeners.add(fn);
    return () => { listeners.delete(fn); };
  },
  get: () => failure,
};
function failed(l: Lang | null) {
  if (l === failure) return;
  failure = l;
  listeners.forEach((fn) => fn());
}

async function applyLanguage(l: Lang) {
  await i18nReady;
  if (requested !== l) return;
  if (!loaded.has(l)) {
    const dict = await load(l);
    if (!loaded.has(l)) {
      i18n.addResourceBundle(l, "translation", dict, true, true);
      loaded.add(l);
    }
  }
  if (requested !== l) return;
  if (i18n.language !== l) await i18n.changeLanguage(l);
  if (requested !== l) return;
  document.documentElement.lang = l;
  try {
    localStorage.setItem("tokencup.lang", l);
  } catch {
    /* storage may be blocked */
  }
}

export function setLanguage(lng: string) {
  const l = norm(lng);
  requested = l;
  failed(null);
  void applyLanguage(l).catch(() => {
    if (requested === l) failed(l);
  });
}

export default i18n;
