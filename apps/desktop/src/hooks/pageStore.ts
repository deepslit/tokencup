import { useSyncExternalStore } from "react";

/** Activity disconnects subscriptions on hidden pages. Read the current
 * snapshot as the page returns, without a second render for its shown flag. */
export function usePageStore<T>(subscribe: (f: () => void) => () => void, get: () => T): T {
  return useSyncExternalStore(subscribe, get);
}
