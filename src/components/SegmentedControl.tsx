import type { ReactNode } from "react";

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

export function SegmentedControl<T extends string>({
  ariaLabel,
  options,
  value,
  onChange,
  compact = false,
}: SegmentedControlProps<T>) {
  const activeIndex = Math.max(
    0,
    options.findIndex((option) => option.value === value),
  );
  const insetPx = compact ? 4 : 6;

  return (
    <div
      className={`palex-segmented${compact ? " palex-segmented--compact" : ""}`}
      role="group"
      aria-label={ariaLabel}
    >
      <span
        className="palex-segmented-thumb"
        aria-hidden="true"
        style={{
          width: `calc((100% - ${insetPx}px) / ${options.length})`,
          transform: `translateX(${activeIndex * 100}%)`,
        }}
      />
      {options.map((option) => {
        const active = option.value === value;
        return (
          <button
            key={option.value}
            type="button"
            className={`palex-segmented-option${active ? " palex-segmented-option--active" : ""}`}
            aria-pressed={active}
            onClick={() => onChange(option.value)}
          >
            {option.icon}
            <span>{option.label}</span>
          </button>
        );
      })}
    </div>
  );
}
