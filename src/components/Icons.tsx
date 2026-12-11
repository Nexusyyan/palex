import type { SVGProps } from "react";
import { BrandLogo, type BrandLogoProps } from "./BrandLogo";

type IconProps = SVGProps<SVGSVGElement> & { size?: number };

function BaseSvg({ size = 16, children, ...props }: IconProps) {
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth={1.75}
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
      {...props}
    >
      {children}
    </svg>
  );
}

export function PalexLogoMark({ size = 18, ...props }: BrandLogoProps) {
  return <BrandLogo size={size} {...props} />;
}

export function SearchIcon(props: IconProps) {
  return (
    <BaseSvg {...props}>
      <circle cx="11" cy="11" r="7" />
      <path d="m20 20-3.8-3.8" />
    </BaseSvg>
  );
}

export function CloseIcon(props: IconProps) {
  return (
    <BaseSvg {...props}>
      <path d="M18 6 6 18" />
      <path d="m6 6 12 12" />
    </BaseSvg>
  );
}

export function PinIcon(props: IconProps) {
  return (
    <BaseSvg {...props}>
      <path d="m12 17 0 5" />
      <path d="M9 10.76a2 2 0 0 1-1.11 1.79l-1.78.9A2 2 0 0 0 5 15.24V17h14v-1.76a2 2 0 0 0-1.11-1.79l-1.78-.9A2 2 0 0 1 15 10.76V6a1 1 0 0 1 1-1 1 1 0 0 0 0-2H8a1 1 0 0 0 0 2 1 1 0 0 1 1 1v4.76Z" />
    </BaseSvg>
  );
}

export function PinFilledIcon(props: IconProps) {
  return (
    <BaseSvg {...props}>
      <path d="m12 17 0 5" />
      <path
        d="M9 10.76a2 2 0 0 1-1.11 1.79l-1.78.9A2 2 0 0 0 5 15.24V17h14v-1.76a2 2 0 0 0-1.11-1.79l-1.78-.9A2 2 0 0 1 15 10.76V6a1 1 0 0 1 1-1 1 1 0 0 0 0-2H8a1 1 0 0 0 0 2 1 1 0 0 1 1 1v4.76Z"
        fill="currentColor"
      />
    </BaseSvg>
  );
}

export function CopyIcon(props: IconProps) {
  return (
    <BaseSvg {...props}>
      <rect width="12" height="12" x="9" y="9" rx="2.5" />
      <path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1" />
    </BaseSvg>
  );
}

export function TrashIcon(props: IconProps) {
  return (
    <BaseSvg {...props}>
      <path d="M3 6h18" />
      <path d="M8 6V4a1.5 1.5 0 0 1 1.5-1.5h5A1.5 1.5 0 0 1 16 4v2" />
      <path d="M19 6v13a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2V6" />
      <path d="M10 11v6" />
      <path d="M14 11v6" />
    </BaseSvg>
  );
}

export function SunIcon(props: IconProps) {
  return (
    <BaseSvg {...props}>
      <circle cx="12" cy="12" r="4" />
      <path d="M12 2.5v2" />
      <path d="M12 19.5v2" />
      <path d="m5.3 5.3 1.4 1.4" />
      <path d="m17.3 17.3 1.4 1.4" />
      <path d="M2.5 12h2" />
      <path d="M19.5 12h2" />
      <path d="m5.3 18.7 1.4-1.4" />
      <path d="m17.3 6.7 1.4-1.4" />
    </BaseSvg>
  );
}

export function MoonIcon(props: IconProps) {
  return (
    <BaseSvg {...props}>
      <path d="M20.5 14.2A8.5 8.5 0 1 1 9.8 3.5a6.8 6.8 0 0 0 10.7 10.7Z" />
    </BaseSvg>
  );
}

export function MonitorIcon(props: IconProps) {
  return (
    <BaseSvg {...props}>
      <rect width="18" height="12" x="3" y="4" rx="2.5" />
      <path d="M8 20h8" />
      <path d="M12 16v4" />
    </BaseSvg>
  );
}

export function SettingsIcon(props: IconProps) {
  return (
    <BaseSvg {...props}>
      <circle cx="12" cy="12" r="3" />
      <path d="M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 1 1-4 0v-.09a1.65 1.65 0 0 0-1-1.51 1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 1 1 0-4h.09a1.65 1.65 0 0 0 1.51-1 1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06a1.65 1.65 0 0 0 1.82.33h.08A1.65 1.65 0 0 0 10 3.09V3a2 2 0 1 1 4 0v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82v.08a1.65 1.65 0 0 0 1.51 1H21a2 2 0 1 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1Z" />
    </BaseSvg>
  );
}

export function ArrowLeftIcon(props: IconProps) {
  return (
    <BaseSvg {...props}>
      <path d="m15 18-6-6 6-6" />
    </BaseSvg>
  );
}

export function AppWindowIcon(props: IconProps) {
  return (
    <BaseSvg {...props}>
      <rect width="18" height="16" x="3" y="4" rx="3" />
      <path d="M3 9h18" />
      <path d="M7.5 6.5h.01" />
      <path d="M10.5 6.5h.01" />
    </BaseSvg>
  );
}

export function TerminalIcon(props: IconProps) {
  return (
    <BaseSvg {...props}>
      <path d="m5 8 5 4-5 4" />
      <path d="M12 16h7" />
    </BaseSvg>
  );
}

export function EqualsIcon(props: IconProps) {
  return (
    <BaseSvg {...props}>
      <path d="M5 9.5h14" />
      <path d="M5 14.5h14" />
    </BaseSvg>
  );
}

export function FileTextIcon(props: IconProps) {
  return (
    <BaseSvg {...props}>
      <path d="M14 3H7a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V8l-5-5Z" />
      <path d="M14 3v5h5" />
      <path d="M9 13h6" />
      <path d="M9 17h4" />
    </BaseSvg>
  );
}

export function ImageIcon(props: IconProps) {
  return (
    <BaseSvg {...props}>
      <rect width="18" height="16" x="3" y="4" rx="2.5" />
      <circle cx="8.5" cy="9.5" r="1.5" />
      <path d="m21 15-4.5-4.5a1.5 1.5 0 0 0-2.1 0L7 18" />
    </BaseSvg>
  );
}

export function FileIcon(props: IconProps) {
  return (
    <BaseSvg {...props}>
      <path d="M14 3H7a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V8l-5-5Z" />
      <path d="M14 3v5h5" />
    </BaseSvg>
  );
}

export function FolderIcon(props: IconProps) {
  return (
    <BaseSvg {...props}>
      <path d="M3 7a2 2 0 0 1 2-2h4.2a2 2 0 0 1 1.5.7L12 7h7a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V7Z" />
    </BaseSvg>
  );
}

export function ShieldIcon(props: IconProps) {
  return (
    <BaseSvg {...props}>
      <path d="M12 3 5 6v6c0 4.6 3 7.8 7 9 4-1.2 7-4.4 7-9V6l-7-3Z" />
      <path d="m9.5 12.2 1.8 1.8 3.6-3.8" />
    </BaseSvg>
  );
}

export function SlidersIcon(props: IconProps) {
  return (
    <BaseSvg {...props}>
      <path d="M4 7h16" />
      <path d="M4 17h16" />
      <circle cx="9" cy="7" r="2.2" fill="currentColor" stroke="none" />
      <circle cx="15" cy="17" r="2.2" fill="currentColor" stroke="none" />
    </BaseSvg>
  );
}

export function ClipboardIcon(props: IconProps) {
  return (
    <BaseSvg {...props}>
      <rect width="8" height="4" x="8" y="2.5" rx="1.2" />
      <path d="M16 4.5h2a2 2 0 0 1 2 2v13a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2v-13a2 2 0 0 1 2-2h2" />
      <path d="M8.5 11.5h7" />
      <path d="M8.5 15.5h5" />
    </BaseSvg>
  );
}

export function SwatchIcon(props: IconProps) {
  return (
    <BaseSvg {...props}>
      <path d="M12 3a9 9 0 0 0 0 18h1.5a2.5 2.5 0 0 0 0-5H12a1.5 1.5 0 0 1 0-3h4a5 5 0 0 0 5-5 5 5 0 0 0-5-5h-4Z" />
      <circle cx="7.5" cy="10.5" r="1" fill="currentColor" stroke="none" />
      <circle cx="10.5" cy="7.5" r="1" fill="currentColor" stroke="none" />
      <circle cx="14.5" cy="7.5" r="1" fill="currentColor" stroke="none" />
    </BaseSvg>
  );
}

export function RefreshIcon(props: IconProps) {
  return (
    <BaseSvg {...props}>
      <path d="M20 6v5h-5" />
      <path d="M4 18v-5h5" />
      <path d="M18.4 10A7 7 0 0 0 6.3 7.3L4 9.5" />
      <path d="M5.6 14a7 7 0 0 0 12.1 2.7L20 14.5" />
    </BaseSvg>
  );
}

export function CheckIcon(props: IconProps) {
  return (
    <BaseSvg {...props}>
      <path d="m5 12.5 4.2 4.2L19 7" />
    </BaseSvg>
  );
}

export function AlertCircleIcon(props: IconProps) {
  return (
    <BaseSvg {...props}>
      <circle cx="12" cy="12" r="9" />
      <path d="M12 8v4.5" />
      <path d="M12 16h.01" />
    </BaseSvg>
  );
}

export function AlertTriangleIcon(props: IconProps) {
  return (
    <BaseSvg {...props}>
      <path d="M10.3 4.3 2.7 17.5A1.8 1.8 0 0 0 4.3 20h15.4a1.8 1.8 0 0 0 1.6-2.5L13.7 4.3a1.9 1.9 0 0 0-3.4 0Z" />
      <path d="M12 9.5v4" />
      <path d="M12 16.8h.01" />
    </BaseSvg>
  );
}

export function CloudSyncIcon(props: IconProps) {
  return (
    <BaseSvg {...props}>
      <path d="M6.8 17.5h9.8a4.2 4.2 0 0 0 .8-8.3A5.8 5.8 0 0 0 6.2 7.8a4.6 4.6 0 0 0 .6 9.7Z" />
      <path d="M10.2 12.2 12 10.4l1.8 1.8" />
      <path d="M12 10.4v4.6" />
    </BaseSvg>
  );
}

export function KeyIcon(props: IconProps) {
  return (
    <BaseSvg {...props}>
      <circle cx="8" cy="15" r="4" />
      <path d="m11 12 8.5-8.5" />
      <path d="m16.5 6.5 2.5 2.5" />
      <path d="m14 9 2 2" />
    </BaseSvg>
  );
}

export function LanMeshIcon(props: IconProps) {
  return (
    <BaseSvg {...props}>
      <rect width="7" height="5" x="2.5" y="4" rx="1.2" />
      <rect width="7" height="5" x="14.5" y="4" rx="1.2" />
      <rect width="7" height="5" x="8.5" y="15" rx="1.2" />
      <path d="M6 9v2.2a1.3 1.3 0 0 0 1.3 1.3h9.4a1.3 1.3 0 0 0 1.3-1.3V9" />
      <path d="M12 12.5V15" />
    </BaseSvg>
  );
}

export function EyeIcon(props: IconProps) {
  return (
    <BaseSvg {...props}>
      <path d="M2.5 12s3.5-6 9.5-6 9.5 6 9.5 6-3.5 6-9.5 6-9.5-6-9.5-6Z" />
      <circle cx="12" cy="12" r="2.7" />
    </BaseSvg>
  );
}

export function EyeOffIcon(props: IconProps) {
  return (
    <BaseSvg {...props}>
      <path d="M9.9 6.3A9.6 9.6 0 0 1 12 6c6 0 9.5 6 9.5 6a16.8 16.8 0 0 1-3.2 3.8" />
      <path d="M6.4 8.2C4 9.7 2.5 12 2.5 12s3.5 6 9.5 6c1.5 0 2.9-.3 4.1-.9" />
      <path d="m3.5 3.5 17 17" />
    </BaseSvg>
  );
}

export function SparkleIcon(props: IconProps) {
  return (
    <BaseSvg {...props}>
      <path d="M12 3.5 14 9l5.5 2L14 13l-2 5.5L10 13l-5.5-2L10 9l2-5.5Z" />
    </BaseSvg>
  );
}

export function PuzzleIcon(props: IconProps) {
  return (
    <BaseSvg {...props}>
      <path d="M14.5 4.5a2 2 0 1 1 3 1.7V9h2a1.5 1.5 0 0 1 1.5 1.5V14h-2a2 2 0 1 0 0 4h2v1.5A1.5 1.5 0 0 1 19.5 21H14v-2a2 2 0 1 0-4 0v2H4.5A1.5 1.5 0 0 1 3 19.5V14h2a2 2 0 1 0 0-4H3V5.5A1.5 1.5 0 0 1 4.5 4H10v2a2 2 0 1 0 4 0V4.5h.5Z" />
    </BaseSvg>
  );
}

export function TranslateIcon(props: IconProps) {
  return (
    <BaseSvg {...props}>
      <path d="M4 6h10" />
      <path d="M9 4v2c0 4-2 7-5 9" />
      <path d="M6 10c1.4 1.8 3.2 3.4 5.5 4.5" />
      <path d="m13 20 3.5-9L20 20" />
      <path d="M14.3 17h4.4" />
    </BaseSvg>
  );
}

export function GlobeIcon(props: IconProps) {
  return (
    <BaseSvg {...props}>
      <circle cx="12" cy="12" r="9" />
      <path d="M3 12h18" />
      <path d="M12 3a13 13 0 0 1 0 18" />
      <path d="M12 3a13 13 0 0 0 0 18" />
    </BaseSvg>
  );
}

export function ServerIcon(props: IconProps) {
  return (
    <BaseSvg {...props}>
      <rect width="18" height="7" x="3" y="4" rx="2" />
      <rect width="18" height="7" x="3" y="13" rx="2" />
      <path d="M7 7.5h.01" />
      <path d="M7 16.5h.01" />
    </BaseSvg>
  );
}

export function CodeIcon(props: IconProps) {
  return (
    <BaseSvg {...props}>
      <path d="m8 8-4 4 4 4" />
      <path d="m16 8 4 4-4 4" />
      <path d="m13.5 5-3 14" />
    </BaseSvg>
  );
}

export function CoinsIcon(props: IconProps) {
  return (
    <BaseSvg {...props}>
      <circle cx="9.5" cy="9.5" r="5.5" />
      <path d="M15.4 9.7a5.5 5.5 0 1 1-5.7 5.7" />
      <path d="M9.5 7v5" />
    </BaseSvg>
  );
}

export function StopIcon(props: IconProps) {
  return (
    <BaseSvg {...props}>
      <rect width="12" height="12" x="6" y="6" rx="2" fill="currentColor" stroke="none" />
    </BaseSvg>
  );
}

export function ExternalLinkIcon(props: IconProps) {
  return (
    <BaseSvg {...props}>
      <path d="M14 5h5v5" />
      <path d="M10 14 19 5" />
      <path d="M19 14v4a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2V7a2 2 0 0 1 2-2h4" />
    </BaseSvg>
  );
}

export function PlusIcon(props: IconProps) {
  return (
    <BaseSvg {...props}>
      <path d="M12 5v14" />
      <path d="M5 12h14" />
    </BaseSvg>
  );
}

export function PowerIcon(props: IconProps) {
  return (
    <BaseSvg {...props}>
      <path d="M12 3v8" />
      <path d="M6.8 6.8a8 8 0 1 0 10.4 0" />
    </BaseSvg>
  );
}

export function ChevronRightIcon(props: IconProps) {
  return (
    <BaseSvg {...props}>
      <path d="m9 6 6 6-6 6" />
    </BaseSvg>
  );
}

export function DownloadIcon(props: IconProps) {
  return (
    <BaseSvg {...props}>
      <path d="M12 4v11" />
      <path d="m7.5 11.5 4.5 4.5 4.5-4.5" />
      <path d="M5 19.5h14" />
    </BaseSvg>
  );
}

export function ChevronUpIcon(props: IconProps) {
  return (
    <BaseSvg {...props}>
      <path d="m6 15 6-6 6 6" />
    </BaseSvg>
  );
}

export function ChevronDownIcon(props: IconProps) {
  return (
    <BaseSvg {...props}>
      <path d="m6 9 6 6 6-6" />
    </BaseSvg>
  );
}

export function ListChecksIcon(props: IconProps) {
  return (
    <BaseSvg {...props}>
      <path d="m3.5 6.5 1.8 1.8 3.2-3.4" />
      <path d="m3.5 12.5 1.8 1.8 3.2-3.4" />
      <path d="M12 6.5h8.5" />
      <path d="M12 12.5h8.5" />
      <path d="M4 18.5h16.5" />
    </BaseSvg>
  );
}

export function SendIcon(props: IconProps) {
  return (
    <BaseSvg {...props}>
      <path d="M21 3 10 14" />
      <path d="m21 3-7 18-4-7-7-4 18-7Z" />
    </BaseSvg>
  );
}

export function UploadIcon(props: IconProps) {
  return (
    <BaseSvg {...props}>
      <path d="M12 16V5" />
      <path d="m7.5 9.5 4.5-4.5 4.5 4.5" />
      <path d="M5 19.5h14" />
    </BaseSvg>
  );
}
