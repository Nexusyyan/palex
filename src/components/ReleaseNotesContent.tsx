import { useMemo } from "react";
import { parseReleaseNotes, type InlineSpan } from "../lib/releaseNotes";

interface ReleaseNotesContentProps {
  raw: string | null | undefined;
  fallback: string;
}

function renderSpans(spans: InlineSpan[]) {
  return spans.map((span, idx) => {
    if (span.kind === "strong") {
      return (
        <strong key={idx} className="palex-rn-strong">
          {span.text}
        </strong>
      );
    }
    if (span.kind === "code") {
      return (
        <code key={idx} className="palex-rn-code ui-tabular">
          {span.text}
        </code>
      );
    }
    return <span key={idx}>{span.text}</span>;
  });
}

export function ReleaseNotesContent({ raw, fallback }: ReleaseNotesContentProps) {
  const parsed = useMemo(() => parseReleaseNotes(raw), [raw]);

  if (parsed.blocks.length === 0) {
    return <div className="palex-update-notes palex-update-notes--empty">{fallback}</div>;
  }

  return (
    <div className="palex-update-notes">
      {parsed.blocks.map((block, idx) => {
        if (block.kind === "heading") {
          return (
            <div key={idx} className="palex-rn-heading">
              {block.text}
            </div>
          );
        }
        if (block.kind === "list") {
          return (
            <ul key={idx} className="palex-rn-list">
              {block.items.map((item, itemIdx) => (
                <li key={itemIdx}>{renderSpans(item)}</li>
              ))}
            </ul>
          );
        }
        return (
          <p key={idx} className="palex-rn-para">
            {renderSpans(block.spans)}
          </p>
        );
      })}
    </div>
  );
}
