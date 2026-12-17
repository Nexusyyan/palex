export type InlineSpan =
  | { kind: "text"; text: string }
  | { kind: "strong"; text: string }
  | { kind: "code"; text: string };

export type ReleaseNotesBlock =
  | { kind: "heading"; text: string }
  | { kind: "list"; items: InlineSpan[][] }
  | { kind: "paragraph"; spans: InlineSpan[] };

export interface ParsedReleaseNotes {
  blocks: ReleaseNotesBlock[];
  compareUrl: string | null;
}

const SKIP_SECTION_PATTERN =
  /^(downloads|downloads\s*&\s*verification|quick\s*start|sha-?256\s*checksums|checksums|installation|verification)\b/i;

const WRAPPER_HEADING_PATTERN = /^what'?s\s+changed$/i;
const APP_TITLE_HEADING_PATTERN = /^[a-z0-9][a-z0-9._\-\s]{0,30}\s+v\d+\.\d+\.\d+/i;
const COMPARE_LINE_PATTERN = /^\*{0,2}full\s+changelog\*{0,2}\s*:\s*(https:\/\/\S+)\s*$/i;
const BUILD_FOOTER_PATTERN = /^>\s*built\s+transparently\s+from\s+source/i;
const GATEKEEPER_FOOTER_PATTERN = /^>\s*on\s+macos,\s+builds\s+are\s+self-signed/i;

function normalizeHeadingLabel(raw: string): string {
  const base = raw.trim().replace(/\s*\/\s*[^/]+$/, "").trim();
  return base || raw.trim();
}

export function parseInlineSpans(input: string): InlineSpan[] {
  const spans: InlineSpan[] = [];
  const text = input.replace(/\[([^\]]+)\]\((https?:\/\/[^)\s]+)\)/g, "$1");
  const tokenRe = /(`[^`]+`|\*\*[^*]+\*\*)/g;
  let cursor = 0;
  let match: RegExpExecArray | null = null;

  while ((match = tokenRe.exec(text)) !== null) {
    if (match.index > cursor) {
      spans.push({ kind: "text", text: text.slice(cursor, match.index) });
    }
    const token = match[0];
    if (token.startsWith("`") && token.endsWith("`") && token.length > 2) {
      spans.push({ kind: "code", text: token.slice(1, -1) });
    } else if (token.startsWith("**") && token.endsWith("**") && token.length > 4) {
      spans.push({ kind: "strong", text: token.slice(2, -2) });
    } else {
      spans.push({ kind: "text", text: token });
    }
    cursor = match.index + token.length;
  }

  if (cursor < text.length) {
    spans.push({ kind: "text", text: text.slice(cursor) });
  }
  return spans;
}

export function parseReleaseNotes(raw: string | null | undefined): ParsedReleaseNotes {
  if (!raw || !raw.trim()) {
    return { blocks: [], compareUrl: null };
  }

  const lines = raw.replace(/\r\n/g, "\n").split("\n");
  const blocks: ReleaseNotesBlock[] = [];
  let compareUrl: string | null = null;
  let skipUntilLevel: number | null = null;
  let inCodeFence = false;
  let pendingList: InlineSpan[][] = [];

  const flushList = () => {
    if (pendingList.length > 0) {
      blocks.push({ kind: "list", items: pendingList });
      pendingList = [];
    }
  };

  for (const rawLine of lines) {
    const trimmed = rawLine.trim();

    if (trimmed.startsWith("```")) {
      inCodeFence = !inCodeFence;
      continue;
    }
    if (inCodeFence) {
      continue;
    }

    const compareMatch = trimmed.match(COMPARE_LINE_PATTERN);
    if (compareMatch) {
      compareUrl = compareMatch[1];
      continue;
    }

    const headingMatch = trimmed.match(/^(#{1,6})\s+(.+?)\s*#*$/);
    if (headingMatch) {
      const level = headingMatch[1].length;
      const headingClean = normalizeHeadingLabel(headingMatch[2].trim());

      if (skipUntilLevel !== null && level <= skipUntilLevel) {
        skipUntilLevel = null;
      }
      if (SKIP_SECTION_PATTERN.test(headingClean)) {
        flushList();
        skipUntilLevel = level;
        continue;
      }
      if (skipUntilLevel !== null) {
        continue;
      }
      if (
        WRAPPER_HEADING_PATTERN.test(headingClean) ||
        (level <= 2 && APP_TITLE_HEADING_PATTERN.test(headingClean))
      ) {
        flushList();
        continue;
      }

      flushList();
      blocks.push({ kind: "heading", text: headingClean });
      continue;
    }

    if (skipUntilLevel !== null) {
      continue;
    }

    if (!trimmed) {
      flushList();
      continue;
    }

    if (
      /^[-*_]{3,}$/.test(trimmed) ||
      /^\|.*\|$/.test(trimmed) ||
      BUILD_FOOTER_PATTERN.test(trimmed) ||
      GATEKEEPER_FOOTER_PATTERN.test(trimmed)
    ) {
      flushList();
      continue;
    }

    const bulletMatch = trimmed.match(/^(?:[-*+]|\d+\.)\s+(.+)$/);
    if (bulletMatch) {
      pendingList.push(parseInlineSpans(bulletMatch[1].trim()));
      continue;
    }

    flushList();
    const cleaned = trimmed.startsWith(">") ? trimmed.replace(/^>\s*/, "") : trimmed;
    if (cleaned) {
      blocks.push({ kind: "paragraph", spans: parseInlineSpans(cleaned) });
    }
  }

  flushList();

  const pruned: ReleaseNotesBlock[] = [];
  for (let i = 0; i < blocks.length; i += 1) {
    const cur = blocks[i];
    if (cur.kind === "heading") {
      const next = blocks[i + 1];
      if (!next || next.kind === "heading") {
        continue;
      }
    }
    pruned.push(cur);
  }

  return { blocks: pruned, compareUrl };
}
