import "./styles/tokens.css";
import "./styles/app.css";
import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { App } from "./App";

if (typeof window !== "undefined") {
  // Suppress default browser/WebView right-click menu on app chrome while preserving
  // native context menus inside editable inputs and selectable code/output blocks.
  window.addEventListener("contextmenu", (event) => {
    const target = event.target as HTMLElement | null;
    if (target) {
      const editable = target.closest(
        'textarea, [contenteditable="true"], input:not([type="checkbox"]):not([type="radio"]):not([type="button"]):not([type="submit"]):not([type="range"])',
      );
      if (editable) return;

      const selectedText = window.getSelection()?.toString().trim() ?? "";
      if (selectedText.length > 0 && target.closest("pre, code, .palex-detail-text-card, .palex-detail-term-output")) {
        return;
      }
    }
    event.preventDefault();
  });
}

const rootEl = document.getElementById("root");
if (rootEl) {
  createRoot(rootEl).render(
    <StrictMode>
      <App />
    </StrictMode>,
  );
}
