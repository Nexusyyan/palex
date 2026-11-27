export function formatByteSize(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 0) return "0 B";
  if (bytes < 1024) return `${Math.round(bytes)} B`;
  const kb = bytes / 1024;
  if (kb < 1024) {
    return `${kb < 10 ? kb.toFixed(1) : Math.round(kb)} KB`;
  }
  const mb = kb / 1024;
  return `${mb.toFixed(1)} MB`;
}

export function formatShortDigest(sha256: string): string {
  if (!sha256) return "";
  return sha256.slice(0, 12);
}

export function isCodeOrUrlText(text: string): boolean {
  const trimmed = text.trim();
  if (!trimmed) return false;
  if (/^https?:\/\/\S+$/i.test(trimmed)) return true;
  if (/^(cargo|pnpm|npm|git|curl|docker|ssh|cd|ls|node)\s/i.test(trimmed)) return true;
  if (trimmed.includes("--") || trimmed.includes("=>") || trimmed.includes("::")) return true;
  if (trimmed.startsWith("{") && trimmed.endsWith("}")) return true;
  return false;
}

export interface RelativeTimeLabels {
  justNow: string;
  minutesAgo: (n: number) => string;
  hoursAgo: (n: number) => string;
  daysAgo: (n: number) => string;
}

export function formatRelativeTime(
  timestampMs: number,
  labels: RelativeTimeLabels,
  nowMs: number = Date.now(),
): string {
  const diffSec = Math.max(0, Math.floor((nowMs - timestampMs) / 1000));
  if (diffSec < 60) {
    return labels.justNow;
  }
  const diffMin = Math.floor(diffSec / 60);
  if (diffMin < 60) {
    return labels.minutesAgo(diffMin);
  }
  const diffHr = Math.floor(diffMin / 60);
  if (diffHr < 24) {
    return labels.hoursAgo(diffHr);
  }
  const diffDay = Math.floor(diffHr / 24);
  return labels.daysAgo(diffDay);
}
