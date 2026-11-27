import { useCallback, useEffect, useLayoutEffect, useRef, useState, type ReactNode } from "react";

export interface SegmentedOption<T extends string> {
  value: T;
  label: string;
  icon?: ReactNode;
}

interface SegmentedControlProps<T extends string> {
  ariaLabel: string;
  options: SegmentedOption<T>[];
  value: T;
  onChange: (next: T) => void;
  compact?: boolean;
}

interface ThumbMetrics {
  left: number;
  width: number;
}

export function SegmentedControl<T extends string>({
  ariaLabel,
  options,
  value,
  onChange,
  compact = false,
}: SegmentedControlProps<T>) {
  const containerRef = useRef<HTMLDivElement | null>(null);
  const optionRefs = useRef<Array<HTMLButtonElement | null>>([]);
  const [thumbRect, setThumbRect] = useState<ThumbMetrics | null>(null);

  const activeIndex = Math.max(
    0,
    options.findIndex((option) => option.value === value),
  );
  const insetHalf = compact ? 2 : 3;
  const insetPx = insetHalf * 2;
  const optionsKey = options.map((option) => `${option.value}:${option.label}`).join("|");

  const measureThumb = useCallback(() => {
    const container = containerRef.current;
    const activeButton = optionRefs.current[activeIndex];
    if (!container || !activeButton) {
      setThumbRect(null);
      return;
    }

    const containerBounds = container.getBoundingClientRect();
    const buttonBounds = activeButton.getBoundingClientRect();

    let nextLeft = 0;
    let nextWidth = 0;

    if (buttonBounds.width > 0 && containerBounds.width > 0) {
      nextLeft = buttonBounds.left - containerBounds.left - container.clientLeft;
      nextWidth = buttonBounds.width;
    } else if (activeButton.offsetWidth > 0) {
      nextLeft = activeButton.offsetLeft;
      nextWidth = activeButton.offsetWidth;
    } else {
      setThumbRect(null);
      return;
    }

    const roundedLeft = Math.round(nextLeft * 2) / 2;
    const roundedWidth = Math.round(nextWidth * 2) / 2;

    setThumbRect((prev) => {
      if (
        prev &&
        Math.abs(prev.left - roundedLeft) < 0.25 &&
        Math.abs(prev.width - roundedWidth) < 0.25
      ) {
        return prev;
      }
      return { left: roundedLeft, width: roundedWidth };
    });
  }, [activeIndex]);

  useLayoutEffect(() => {
    measureThumb();
  }, [measureThumb, optionsKey, compact]);

  useEffect(() => {
    const container = containerRef.current;
    if (!container) return;

    let observer: ResizeObserver | null = null;
    if (typeof ResizeObserver !== "undefined") {
      observer = new ResizeObserver(() => {
        measureThumb();
      });
      observer.observe(container);
      for (const btn of optionRefs.current) {
        if (btn) observer.observe(btn);
      }
    }

    window.addEventListener("resize", measureThumb);

    let cancelled = false;
    const fonts = typeof document !== "undefined" ? document.fonts : undefined;
    if (fonts?.ready) {
      void fonts.ready.then(() => {
        if (!cancelled) measureThumb();
      });
    }

    return () => {
      cancelled = true;
      observer?.disconnect();
      window.removeEventListener("resize", measureThumb);
    };
  }, [measureThumb, optionsKey, compact]);

  const thumbStyle = thumbRect
    ? {
        width: `${thumbRect.width}px`,
        transform: `translateX(${thumbRect.left}px)`,
      }
    : {
        width: `calc((100% - ${insetPx}px) / ${options.length})`,
        transform: `translateX(calc(${insetHalf}px + ${activeIndex * 100}%))`,
      };

  return (
    <div
      ref={containerRef}
      className={`palex-segmented${compact ? " palex-segmented--compact" : ""}`}
      role="group"
      aria-label={ariaLabel}
    >
      <span
        className="palex-segmented-thumb"
        aria-hidden="true"
        style={thumbStyle}
      />
      {options.map((option, idx) => {
        const active = option.value === value;
        return (
          <button
            key={option.value}
            ref={(el) => {
              optionRefs.current[idx] = el;
            }}
            type="button"
            className={`palex-segmented-option${active ? " palex-segmented-option--active" : ""}`}
            aria-pressed={active}
            onClick={() => onChange(option.value)}
          >
            {option.icon}
            <span className="palex-segmented-label">{option.label}</span>
          </button>
        );
      })}
    </div>
  );
}
