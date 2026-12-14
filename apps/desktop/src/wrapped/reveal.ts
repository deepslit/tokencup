/** Local un-masking for the swear chips (the backend only sends masked words). */
const MAP: Record<string, string> = {
  "f**k": "fuck",
  "f*ck": "fuck",
  "sh*t": "shit",
  "s**t": "shit",
  "d*mn": "damn",
  "wt*": "wtf",
  "卧*": "卧槽",
  "我*": "我靠",
  "傻*": "傻逼",
  "妈*": "妈的",
  "靠*": "靠北",
  "尼*": "尼玛",
  "草*": "草泥马",
};

export const unmask = (masked: string): string => MAP[masked.toLowerCase()] ?? masked;
