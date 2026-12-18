// Printed order is stable across languages, formats and installations.
const collection = [
  ["ANMV", "夜幕落下，我的舰队才刚出发。", "My fleet sets sail after dark.", "#192168", "#6276ff", "#8df4ff"],
  ["ANMT", "夜里只说一句，整队开工。", "One word starts the night crew.", "#382040", "#df6034", "#ffdd8e"],
  ["ANSV", "剧本写到深夜，开机就交给 AI。", "I write the script. AI rolls the camera.", "#361046", "#a34db2", "#ffb1d6"],
  ["ANST", "月亮值夜班，我等着收工。", "The moon takes the late shift.", "#06343f", "#1a9295", "#ffe794"],
  ["ADMV", "每条航线，都有我的飞行计划。", "Every route has a flight plan.", "#063554", "#008ea8", "#ffdf94"],
  ["ADMT", "我按下开关，整条线就活了。", "One switch starts the whole line.", "#4a271f", "#e67420", "#ffe27f"],
  ["ADSV", "我把想法画成图，AI 把它搭起来。", "I draw the plans. AI builds them.", "#542137", "#e55463", "#aaf0ff"],
  ["ADST", "话交代完了，咖啡才刚泡好。", "Brief sent before the coffee brews.", "#5c1c2d", "#ea5848", "#ffd69c"],
  ["HNMV", "夜越深，手里的航线越清晰。", "A steady hand on every night flight.", "#231956", "#6c42e9", "#5eeaff"],
  ["HNMT", "夜巡一圈，每条线都往前走。", "One night patrol moves every thread.", "#10284c", "#078690", "#8fffe5"],
  ["HNSV", "夜深了，搭档还在听我说。", "Still talking shop past midnight.", "#3f1550", "#a344af", "#ffc1e5"],
  ["HNST", "趁世界安静，把细节打磨好。", "Quiet hours for the finest details.", "#202245", "#3455a0", "#ffd687"],
  ["HDMV", "几条线一起跑，细节一个不漏。", "Eyes on every moving part.", "#073637", "#11836d", "#d2ffac"],
  ["HDMT", "一句批注，让几条线继续跑。", "Short notes keep every thread moving.", "#5a2137", "#df4741", "#ffe196"],
  ["HDSV", "把思路讲透，再一起写下一行。", "Think it through. Write it together.", "#103937", "#26977f", "#ffe6a0"],
  ["HDST", "一次一行，磨到刚刚好。", "One line at a time, until it feels right.", "#532846", "#ca6854", "#81f8fc"],
] as const;

export function collectible(code: string) {
  const index = collection.findIndex(([key]) => key === code);
  if (index < 0) return null;
  const [, zh, en, base, light, accent] = collection[index];
  return { code, index, zh, en, base, light, accent };
}

export function posterAmount(total: number, chinese: boolean) {
  const scales: [number, string][] = chinese
    ? [
        [1e12, "万亿"],
        [1e8, "亿"],
        [1e4, "万"],
      ]
    : [
        [1e12, "T"],
        [1e9, "B"],
        [1e6, "M"],
        [1e3, "K"],
      ];
  const [unit, suffix] = scales.find(([threshold]) => total >= threshold) ?? [1, ""];
  const n = total / unit;
  return { number: n.toLocaleString(chinese ? "zh-CN" : "en-US", { maximumFractionDigits: n >= 100 ? 1 : 2 }), suffix };
}
