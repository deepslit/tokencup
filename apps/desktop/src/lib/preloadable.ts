/* eslint-disable @typescript-eslint/no-explicit-any -- React.lazy is typed over ComponentType<any> */
import { lazy, type ComponentType, type LazyExoticComponent } from "react";
import { retry } from "./retry";

export type Preloadable<T extends ComponentType<any>> = LazyExoticComponent<T> & { preload: () => Promise<T> };

/**
 * `React.lazy` that doesn't suspend once its code is loaded. A plain lazy component suspends on first render even
 * when its chunk is already there (it resolves through an async `.then`), and React reveals content that suspended
 * behind a fallback on a 300 ms throttle: that throttle was most of a cold open (PERF-10X.md, measured 309 ms idle
 * of 404 ms). Here, after `preload()` resolved, the lazy factory returns a thenable that calls back synchronously,
 * so React renders the component in the same pass. Before that, it behaves like `lazy`.
 */
export function preloadable<T extends ComponentType<any>>(load: () => Promise<T>): Preloadable<T> {
  let done: T | null = null;
  let p: Promise<T> | null = null;
  const preload = () =>
    (p ??= retry(load).then(
      (c) => (done = c),
      (e: unknown) => {
        p = null;
        throw e;
      },
    ));
  const Component = lazy(() => {
    const c = done;
    if (c) return { then: (res: (m: { default: T }) => void) => res({ default: c }) } as unknown as Promise<{ default: T }>;
    return preload().then((x) => ({ default: x }));
  });
  return Object.assign(Component, { preload });
}
