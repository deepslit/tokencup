import { useId } from "react";

/**
 * The "water level" mark (docs/design/BRAND.md): a cup from above, the rim is the limit, the liquid what is left.
 * Drawn after `assets/brand/tokencup-small.svg`, the master for 32 px and below, the only size the app uses.
 */
export function Logo({ className }: { className?: string }) {
  const id = useId();
  return (
    <svg viewBox="0 0 64 64" className={className} role="img" aria-label="Tokencup">
      <clipPath id={id}>
        <circle cx="32" cy="32" r="15.05" />
      </clipPath>
      <rect width="64" height="64" rx="15" fill="#1d1f24" />
      <circle cx="32" cy="32" r="20.5" fill="none" stroke="#f4f1ec" strokeWidth="6.5" />
      <path clipPath={`url(#${id})`} d="M15.95 31.5C22.37 27.3 25.58 27.3 32 31.5S41.63 35.7 48.05 31.5V52H15.95Z" fill="#f0643c" />
    </svg>
  );
}
