import { win32 } from "node:path";

// Cargo prefers encoded flags over RUSTFLAGS. Keep the original argument
// boundaries, including paths with spaces and flags containing quotes.
export function buildEnvironment(env, paths) {
  const flags = env.CARGO_ENCODED_RUSTFLAGS?.split("\x1f") ?? env.RUSTFLAGS?.split(/\s+/).filter(Boolean) ?? [];
  const trims = [];
  // rustc uses the last matching prefix. Prefer the most specific root.
  for (const [name, path] of Object.entries(paths).sort((a, b) => a[1].length - b[1].length)) {
    const native = win32.normalize(path);
    const forward = native.replaceAll("\\", "/");
    for (const prefix of new Set([native, forward, path])) {
      flags.push("--remap-path-prefix=" + prefix + "=" + name);
    }
    trims.push('"/d1trimfile:' + forward.replace(/\/$/, "") + '/"');
  }
  const result = { ...env, CARGO_ENCODED_RUSTFLAGS: flags.join("\x1f"), CC_SHELL_ESCAPED_FLAGS: "1" };
  for (const key of ["CFLAGS", "CXXFLAGS"]) result[key] = [env[key], ...trims].filter(Boolean).join(" ");
  return result;
}

export function scanPaths(bytes, paths, codePage) {
  const normalize = text => text.toLowerCase().replaceAll("\\", "/");
  const roots = Object.values(paths).map(path => normalize(win32.resolve(path)));
  const user = "/" + normalize(win32.basename(paths.home)) + "/";
  const labels = { 932: "shift_jis", 936: "gbk", 949: "euc-kr", 950: "big5", 54936: "gb18030" };
  const ansi = codePage === 65001 ? null : new TextDecoder(labels[codePage] ?? "windows-" + codePage);
  const length = Math.max(user.length, ...roots.map(root => root.length));
  const offsets = new Set();

  // Decode at each possible path start. An arbitrary preceding byte can otherwise
  // swallow the drive letter in a double-byte code page. PE strings can also be
  // unaligned. Count each byte offset once across overlapping encodings.
  function check(start, wide) {
    const slice = bytes.subarray(start, start + 4 * length);
    const matches = text => {
      const path = normalize(text);
      return path.startsWith(user) || roots.some(root => path.startsWith(root));
    };
    if (matches(slice.toString(wide ? "utf16le" : "utf8")) ||
        (!wide && ansi && matches(ansi.decode(slice)))) offsets.add(start);
  }
  for (let i = 0; i < bytes.length; i++) {
    if (bytes[i] === 58) { // drive colon
      if (i >= 1) check(i - 1, false);
      if (i >= 2 && bytes[i - 1] === 0 && bytes[i + 1] === 0) check(i - 2, true);
    } else if (bytes[i] === 47 || bytes[i] === 92) { // user folder or UNC root
      check(i, bytes[i + 1] === 0);
    }
  }
  return offsets.size;
}
