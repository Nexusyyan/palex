import { useId, type SVGProps } from "react";

export type BrandLogoVariant = "mono" | "tile";

export interface BrandLogoProps extends SVGProps<SVGSVGElement> {
  size?: number;
  variant?: BrandLogoVariant;
}

export function BrandLogo({
  size = 18,
  variant = "mono",
  ...props
}: BrandLogoProps) {
  const uid = useId();

  if (variant === "tile") {
    const bgId = `palex-tile-bg-${uid}`;
    const glowId = `palex-tile-glow-${uid}`;
    const paperId = `palex-tile-paper-${uid}`;

    return (
      <svg
        width={size}
        height={size}
        viewBox="96 96 832 832"
        fill="none"
        aria-hidden="true"
        {...props}
      >
        <defs>
          <linearGradient
            id={bgId}
            x1="512"
            y1="96"
            x2="512"
            y2="928"
            gradientUnits="userSpaceOnUse"
          >
            <stop offset="0%" stopColor="#e25d3f" />
            <stop offset="100%" stopColor="#ba391f" />
          </linearGradient>
          <radialGradient
            id={glowId}
            cx="340"
            cy="260"
            r="540"
            gradientUnits="userSpaceOnUse"
          >
            <stop offset="0%" stopColor="#ffd5bc" stopOpacity="0.24" />
            <stop offset="100%" stopColor="#ffd5bc" stopOpacity="0" />
          </radialGradient>
          <linearGradient
            id={paperId}
            x1="612"
            y1="410"
            x2="612"
            y2="798"
            gradientUnits="userSpaceOnUse"
          >
            <stop offset="0%" stopColor="#ffffff" />
            <stop offset="100%" stopColor="#f6f0e6" />
          </linearGradient>
        </defs>
        <rect x="96" y="96" width="832" height="832" rx="196" fill={`url(#${bgId})`} />
        <rect x="96" y="96" width="832" height="832" rx="196" fill={`url(#${glowId})`} />
        <rect
          x="98"
          y="98"
          width="828"
          height="828"
          rx="194"
          stroke="#fff6ee"
          strokeOpacity="0.20"
          strokeWidth="4"
        />
        <rect x="218" y="226" width="388" height="388" rx="108" fill="#fbfaf8" opacity="0.48" />
        <circle cx="342" cy="346" r="34" fill="#fbfaf8" opacity="0.92" />
        <rect x="418" y="428" width="388" height="388" rx="108" fill="#7c2110" opacity="0.22" />
        <rect x="418" y="410" width="388" height="388" rx="108" fill={`url(#${paperId})`} />
        <rect x="418" y="410" width="188" height="204" rx="64" fill="#df583b" opacity="0.14" />
        <path
          d="M512 430 C521 487 535 501 592 510 C535 519 521 533 512 590 C503 533 489 519 432 510 C489 501 503 487 512 430 Z"
          fill="#cf4529"
        />
        <rect x="498" y="654" width="224" height="44" rx="22" fill="#cf4529" opacity="0.28" />
      </svg>
    );
  }

  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 24 24"
      fill="none"
      aria-hidden="true"
      {...props}
    >
      <rect
        x="3.2"
        y="3.4"
        width="11.2"
        height="11.2"
        rx="3.2"
        fill="currentColor"
        opacity="0.45"
      />
      <path
        fillRule="evenodd"
        clipRule="evenodd"
        d="M12.6 9.4h4.8a3.4 3.4 0 0 1 3.4 3.4v4.8a3.4 3.4 0 0 1-3.4 3.4h-4.8a3.4 3.4 0 0 1-3.4-3.4v-4.8a3.4 3.4 0 0 1 3.4-3.4Zm2.4 2.4c.35 1.8.8 2.25 2.6 2.6-1.8.35-2.25.8-2.6 2.6-.35-1.8-.8-2.25-2.6-2.6 1.8-.35 2.25-.8 2.6-2.6Z"
        fill="currentColor"
      />
    </svg>
  );
}
