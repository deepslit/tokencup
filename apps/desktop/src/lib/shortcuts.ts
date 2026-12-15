/*
 * Shortcut labels as each system writes them: "Ctrl+Shift+U" on Windows and Linux, "⇧⌘U" on macOS.
 * Accelerators are Tauri's ("CmdOrCtrl+Shift+U"). Pure, so it runs under `node --test` (shortcuts.test.ts).
 */

export const isMac = typeof navigator !== "undefined" && /Mac|iPhone|iPad/.test(navigator.userAgent);

const MAC: Record<string, string> = {
  CmdOrCtrl: "⌘", CommandOrControl: "⌘", Cmd: "⌘", Command: "⌘", Super: "⌘", Meta: "⌘",
  Ctrl: "⌃", Control: "⌃", Alt: "⌥", Option: "⌥", Shift: "⇧",
};
// Apple's order of modifier symbols.
const MAC_ORDER = ["⌃", "⌥", "⇧", "⌘"];

/** The key caps of an accelerator, modifiers first. */
export function shortcutKeys(accelerator: string, mac = isMac): string[] {
  const parts = accelerator.split("+").filter(Boolean);
  if (!mac) return parts.map((part) => (["CmdOrCtrl", "CommandOrControl", "Control"].includes(part) ? "Ctrl" : part));
  const keys = parts.map((part) => MAC[part] ?? part);
  return [...MAC_ORDER.filter((mod) => keys.includes(mod)), ...keys.filter((key) => !MAC_ORDER.includes(key))];
}

/** One label. macOS writes the symbols together; elsewhere `separator` joins the keys. */
export const shortcutLabel = (accelerator: string, mac = isMac, separator = "+"): string =>
  shortcutKeys(accelerator, mac).join(mac ? "" : separator);
