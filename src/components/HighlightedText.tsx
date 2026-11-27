import type { ReactNode } from "react";

interface HighlightedTextProps {
  text: string;
  indices: number[];
}

export function HighlightedText({ text, indices }: HighlightedTextProps) {
  if (!indices || indices.length === 0) {
    return <>{text}</>;
  }

  const chars = Array.from(text);
  const indexSet = new Set(
    indices.filter((i) => Number.isInteger(i) && i >= 0 && i < chars.length),
  );
  if (indexSet.size === 0) {
    return <>{text}</>;
  }

  const nodes: ReactNode[] = [];
  let cursor = 0;

  while (cursor < chars.length) {
    const isHit = indexSet.has(cursor);
    let end = cursor + 1;
    while (end < chars.length && indexSet.has(end) === isHit) {
      end += 1;
    }
    const chunk = chars.slice(cursor, end).join("");
    if (isHit) {
      nodes.push(
        <mark key={cursor} className="palex-match">
          {chunk}
        </mark>,
      );
    } else {
      nodes.push(<span key={cursor}>{chunk}</span>);
    }
    cursor = end;
  }

  return <>{nodes}</>;
}
