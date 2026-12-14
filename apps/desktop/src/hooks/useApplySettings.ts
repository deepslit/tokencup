import { useEffect } from "react";
import { useSettings } from "@/data/queries";
import { setLanguage } from "@/i18n";
import { applyPalette } from "@/lib/palette";
import { useTheme } from "./theme";

/** Mirror persisted AppSettings (theme, language, palette) into this window. */
export function useApplySettings() {
  const { data } = useSettings();
  const { pref, setPref } = useTheme();
  useEffect(() => {
    if (!data) return;
    if (data.theme !== pref) setPref(data.theme);
    if (data.language) setLanguage(data.language);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [data?.theme, data?.language]);
  const palette = data?.palette;
  useEffect(() => {
    if (data) applyPalette(palette);
  }, [data, palette]);
}
