/// <reference types="node" />
import assert from "node:assert/strict";
import { test } from "node:test";
import { isProviderUrl, sameProviderOrigin } from "./providerInput.ts";

test("a public provider URL accepts paths, ports, local hosts and IPv6", () => {
  for (const value of ["https://example.invalid/v1", "http://localhost:9123", " https://[::1]:1234/ "]) {
    assert.equal(isProviderUrl(value), true);
  }
});
test("manual provider URLs do not accept embedded credentials, queries or fragments", () => {
  for (const value of ["", "https://", "https://fake@example.invalid", "https://foo:bar@example.invalid",
    "https://example.invalid/#copy", "https://example.invalid/?", "https://example.invalid/?value=1",
    "not a URL", "file:///x", "https://exa mple.invalid", "https://example.invalid:99999"]) {
    assert.equal(isProviderUrl(value), false);
  }
});

test("only the same normalized origin can reuse the stored key", () => {
  const base = "https://one.example.invalid/v1";
  assert.equal(sameProviderOrigin(base, " https://ONE.example.invalid:443/v2 "), true);
  for (const target of ["https://two.example.invalid", "https://one.example.invalid:9999", "http://one.example.invalid/v1", "invalid"]) {
    assert.equal(sameProviderOrigin(base, target), false);
  }
  assert.equal(sameProviderOrigin(null, base), false);
});
