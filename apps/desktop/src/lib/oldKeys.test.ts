import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import { runInNewContext } from "node:vm";

/** Preference setup runs in the head, before the body and the recovery controls exist. */
const html = readFileSync(new URL("../../index.html", import.meta.url), "utf8");
const scripts = [...html.slice(0, html.indexOf("</head>")).matchAll(/<script>([\s\S]*?)<\/script>/g)].map((m) => m[1]!);
type Keys = Record<string, string>;

/** Like a real Storage: the saved keys are its own enumerable properties, the methods are not. */
function storage(keys: Keys, full = false): Keys {
  const define = (o: object, name: string, value: unknown) => Object.defineProperty(o, name, { value, enumerable: false });
  define(keys, "getItem", (k: string) => (Object.hasOwn(keys, k) ? keys[k] : null));
  define(keys, "setItem", (k: string, v: string) => {
    if (full) throw new Error("QuotaExceededError");
    keys[k] = v;
  });
  return keys;
}
function open(localStorage: Keys | null, sessionStorage: Keys, pathname = "/") {
  const dataset: Keys = {};
  const window = {
    get localStorage() {
      if (!localStorage) throw new Error("SecurityError");
      return localStorage;
    },
    sessionStorage,
  };
  const context = { window, localStorage, sessionStorage, location: { pathname }, matchMedia: () => ({ matches: false }), document: { documentElement: { dataset } } };
  for (const s of scripts) runInNewContext(s, context);
  return dataset;
}

test("old preferences are copied before the first paint, in the main window and the widget", () => {
  for (const path of ["/", "/widget"]) {
    const local = storage({ "ccpulse.theme": "dark", "ccpulse.palette": "aurora", "ccpulse.historyDiscoverySeen": "a,b", "ccpulse.wrapped.hidden.2026": "1", "ccpulse.mock.settings": "{}", other: "x" });
    const session = storage({ "ccpulse.range": "7d" });
    const look = open(local, session, path);
    assert.equal(look.theme, "dark");
    assert.equal(look.palette, "aurora");
    assert.equal(local["tokencup.historyDiscoverySeen"], "a,b");
    assert.equal(local["tokencup.wrapped.hidden.2026"], "1");
    assert.equal(local["tokencup.mock.settings"], undefined);
    assert.equal(session["tokencup.range"], "7d");
    // the old keys stay
    assert.equal(local["ccpulse.theme"], "dark");
  }
});

test("a value saved under the new name wins, and one cleared later stays cleared", () => {
  const local = storage({ "ccpulse.theme": "dark", "ccpulse.palette": "aurora", "tokencup.theme": "light" });
  assert.equal(open(local, storage({})).theme, "light");
  delete local["tokencup.palette"]; // back to the default palette
  const look = open(local, storage({}));
  assert.equal(look.palette, undefined);
  assert.equal(local["tokencup.palette"], undefined);
});

test("a new install and blocked or full storage still open", () => {
  assert.equal(open(storage({}), storage({})).theme, "light");
  open(null, storage({}));
  const full = storage({ "ccpulse.theme": "dark" }, true);
  open(full, storage({}));
  // not marked as done, so the next window tries again
  assert.equal(full["tokencup.copiedOldKeys"], undefined);
});

test("the standalone recovery UI handles slow startup, late success, and a root crash", () => {
  const body = html.slice(html.indexOf("<body>"));
  const script = body.match(/<script>([\s\S]*?)<\/script>/)?.[1];
  assert.ok(script);
  const events = new Map<string, () => void>();
  const button = { title: "", textContent: "", onclick: () => {} };
  const status = { textContent: "" };
  const panel = { hidden: true, className: "", querySelector: (tag: string) => tag === "button" ? button : status };
  let slow: (() => void) | undefined;
  let reloads = 0;
  runInNewContext(script, {
    document: { getElementById: () => panel, documentElement: { lang: "zh-CN" } },
    location: { pathname: "/widget", reload: () => reloads++ },
    localStorage: storage({ "tokencup.lang": "en" }),
    setTimeout: (fn: () => void) => { slow = fn; return 4; },
    clearTimeout: () => { slow = undefined; },
    window: {
      addEventListener: (type: string, fn: () => void) => events.set(type, fn),
      removeEventListener: (type: string) => events.delete(type),
    },
  });
  assert.equal(panel.hidden, true);
  assert.equal(panel.className, "compact");
  assert.ok(slow);
  slow();
  assert.equal(panel.hidden, false);
  assert.equal(button.textContent, "Retry");
  assert.match(status.textContent, /longer/);
  events.get("tokencup:mounted")!();
  assert.equal(panel.hidden, true);
  assert.equal(slow, undefined);
  assert.equal(events.has("error"), false);
  events.get("tokencup:failed")!();
  assert.equal(panel.hidden, false);
  assert.match(status.textContent, /couldn't load/);
  assert.equal(reloads, 0);
  button.onclick();
  assert.equal(reloads, 1);
});
