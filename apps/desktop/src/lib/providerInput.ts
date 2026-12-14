/** Match the store's public base URL format. It is separate from the credential field. */
export function isProviderUrl(raw: string) {
  const s = raw.trim();
  if (!/^https?:\/\//i.test(s) || /[\s?#\\]/.test(s)) return false;
  try {
    const url = new URL(s);
    return !!url.hostname && !url.username && !url.password;
  } catch {
    return false;
  }
}

/** A path edit can keep the stored key. A new destination needs its own key. */
export function sameProviderOrigin(before: string | null, after: string): boolean {
  if (!before || !isProviderUrl(before) || !isProviderUrl(after)) return false;
  return new URL(before).origin === new URL(after).origin;
}
