import { useId, type SVGProps } from "react";

export type BrandLogoVariant = "mono" | "tile";

export interface BrandLogoProps extends SVGProps<SVGSVGElement> {
  size?: number;
  variant?: BrandLogoVariant;
}

const SQUIRCLE_TILE_PATH =
  "M 512 64 L 718 64 C 868 64 960 156 960 306 L 960 718 C 960 868 868 960 718 960 L 306 960 C 156 960 64 868 64 718 L 64 306 C 64 156 156 64 306 64 Z";

const CMD_PATH_TILE =
  "M 410 698 A 82 82 0 1 1 328 616 L 696 616 A 82 82 0 1 1 614 698 L 614 326 A 82 82 0 1 1 696 408 L 328 408 A 82 82 0 1 1 410 326 Z";

const CMD_PATH_MONO =
  "M 9.2 17.75 A 2.95 2.95 0 1 1 6.25 14.8 L 17.75 14.8 A 2.95 2.95 0 1 1 14.8 17.75 L 14.8 6.25 A 2.95 2.95 0 1 1 17.75 9.2 L 6.25 9.2 A 2.95 2.95 0 1 1 9.2 6.25 Z";

/* Official Palex brand component (Sunlit Command Knot L4):
 * - "mono": currentColor command knot for compact chrome & terracotta tiles
 * - "tile": Ceramic-White G2 squircle + warm sunrise gold-apricot-coral-rose command knot
 */
export function BrandLogo({
  size = 18,
  variant = "mono",
  ...props
}: BrandLogoProps) {
  const uid = useId().replace(/:/g, "");

  if (variant === "tile") {
    const bgId = `palex-tile-bg-${uid}`;
    const glowId = `palex-tile-glow-${uid}`;
    const knotId = `palex-tile-knot-${uid}`;

    return (
      <svg
        width={size}
        height={size}
        viewBox="56 56 912 912"
        fill="none"
        aria-hidden="true"
        {...props}
      >
        <defs>
          <linearGradient
            id={bgId}
            x1="120"
            y1="100"
            x2="900"
            y2="924"
            gradientUnits="userSpaceOnUse"
          >
            <stop offset="0%" stopColor="#ffffff" />
            <stop offset="72%" stopColor="#feffff" />
            <stop offset="100%" stopColor="#fff8f3" />
          </linearGradient>
          <radialGradient
            id={glowId}
            cx="680"
            cy="280"
            r="520"
            gradientUnits="userSpaceOnUse"
          >
            <stop offset="0%" stopColor="#fb923c" stopOpacity="0.11" />
            <stop offset="100%" stopColor="#fb923c" stopOpacity="0" />
          </radialGradient>
          <linearGradient
            id={knotId}
            x1="240"
            y1="240"
            x2="784"
            y2="784"
            gradientUnits="userSpaceOnUse"
          >
            <stop offset="0%" stopColor="#fbbf24" />
            <stop offset="45%" stopColor="#fb923c" />
            <stop offset="78%" stopColor="#f43f5e" />
            <stop offset="100%" stopColor="#ec4899" />
          </linearGradient>
        </defs>
        <path d={SQUIRCLE_TILE_PATH} fill={`url(#${bgId})`} />
        <path d={SQUIRCLE_TILE_PATH} fill={`url(#${glowId})`} />
        <path
          d={SQUIRCLE_TILE_PATH}
          fill="none"
          stroke="#e7d8cc"
          strokeOpacity="0.78"
          strokeWidth="12"
        />
        <path
          d={CMD_PATH_TILE}
          stroke={`url(#${knotId})`}
          strokeWidth="84"
          strokeLinecap="round"
          strokeLinejoin="round"
        />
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
      <path
        d={CMD_PATH_MONO}
        stroke="currentColor"
        strokeWidth={2.3}
        strokeLinecap="round"
        strokeLinejoin="round"
      />
    </svg>
  );
}
