/**
 * A formatted value with its unit stepped back — "$12.40" → small "$" + 12.40, "0.85 s" → 0.85 + small "s",
 * "42%" → 42 + small "%". `lg` for display sizes (the sign hangs from the cap line), default for table text.
 * "—" is drawn in ink-4.
 */
export function Units({ text, lg = false }: { text: string; lg?: boolean }) {
  if (text === "—") return <span className="text-ink-4">—</span>;
  const m = /^([^\d−+-]*)([−+-]?[\d.,\s]*\d)(.*)$/.exec(text);
  if (!m) return <>{text}</>;
  const [, lead, num, tail] = m;
  return (
    <>
      {lead && <span className={lg ? "pl-unit pl-unit-cap" : "pl-u-lead"}>{lead}</span>}
      {num}
      {tail && <span className={lg ? "pl-u-tail pl-u-tail-lg" : "pl-u-tail"}>{tail.trim()}</span>}
    </>
  );
}
