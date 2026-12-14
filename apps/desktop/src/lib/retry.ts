/** A page chunk whose import fails (webview busy, file briefly locked) is tried twice more before the page shows
 *  its error card (RouteBoundary). */
export async function retry<T>(f: () => Promise<T>, left = 2): Promise<T> {
  try {
    return await f();
  } catch (e) {
    if (left <= 0) throw e;
    await new Promise((r) => setTimeout(r, 400));
    return retry(f, left - 1);
  }
}
