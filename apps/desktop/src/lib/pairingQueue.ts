/** The listener has a single pairing code per window. Finish revoking a previous request before
 * issuing another, even if React already unmounted the first panel. Keep only completion in the queue. */
export function pairingQueue<T>(issue: () => Promise<T>, revoke: () => Promise<void>) {
  let tail = Promise.resolve();
  const enqueue = <V,>(run: () => Promise<V>) => {
    const result = tail.then(run);
    tail = result.then(() => undefined, () => undefined);
    return result;
  };
  return {
    issue: () => enqueue(issue),
    revoke: () => enqueue(revoke),
  };
}
