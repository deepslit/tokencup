/// <reference types="node" />
import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import { test } from "node:test";
import en from "./en.ts";
import zh from "./zh-CN.ts";

const src = new URL("../", import.meta.url);
const read = (path: string) => readFileSync(new URL(path, src), "utf8");

/** wrapped/i18n.ts registers its texts itself and can't be imported here: take its two object literals. */
function wrapped(): Record<"zh" | "en", object> {
  const text = read("wrapped/i18n.ts");
  const body = text.slice(text.indexOf("const zh ="), text.indexOf("function registerWrapped")).replace(/^const en: .*? = /m, "const en = ");
  return new Function(`${body}; return { zh, en };`)();
}

function has(dict: object, key: string): boolean {
  const path = key.split(".");
  const last = path.pop()!;
  let at: unknown = dict;
  for (const part of path) at = (at as Record<string, unknown> | undefined)?.[part];
  return typeof at === "object" && at !== null && [last, `${last}_one`, `${last}_other`].some((k) => k in at);
}

test("every literal t(\"a.b\") key has a text in both languages", () => {
  const extra = wrapped();
  const dicts = { "zh-CN": { ...zh, ...extra.zh }, en: { ...en, ...extra.en } };
  const missing = new Set<string>();
  let seen = 0;
  for (const name of readdirSync(src, { recursive: true, encoding: "utf8" })) {
    const file = name.replaceAll("\\", "/");
    if (!/\.tsx?$/.test(file) || file.endsWith(".test.ts")) continue;
    for (const [, key] of read(file).matchAll(/\bt\(\s*"([\w-]+(?:\.[\w-]+)+)"/g)) {
      seen++;
      for (const [lang, dict] of Object.entries(dicts)) if (!has(dict, key)) missing.add(`${lang} ${key} (${file})`);
    }
  }
  assert.ok(seen > 500, `only ${seen} keys found`);
  assert.deepEqual([...missing], []);
});
