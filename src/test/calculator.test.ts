import { describe, expect, it } from "vitest";
import { evaluateCalculator } from "../lib/calculator";
import { fuzzyScoreText } from "../lib/fuzzy";

describe("evaluateCalculator", () => {
  it("evaluates arithmetic expressions with operator precedence", () => {
    expect(evaluateCalculator("48 * 12")).toBe("576");
    expect(evaluateCalculator("2 + 3 * 4")).toBe("14");
    expect(evaluateCalculator("(2 + 3) * 4")).toBe("20");
    expect(evaluateCalculator("2 ^ 3 ^ 2")).toBe("512");
    expect(evaluateCalculator("17 % 5")).toBe("2");
    expect(evaluateCalculator("-15 + 40")).toBe("25");
    expect(evaluateCalculator("0.1 + 0.2")).toBe("0.3");
  });

  it("ignores plain numbers and invalid expressions", () => {
    expect(evaluateCalculator("2026")).toBeNull();
    expect(evaluateCalculator("")).toBeNull();
    expect(evaluateCalculator("hello + world")).toBeNull();
    expect(evaluateCalculator("10 / 0")).toBeNull();
    expect(evaluateCalculator("(10 + 2")).toBeNull();
  });
});

describe("fuzzyScoreText", () => {
  it("returns matched character indices and ranks prefix matches higher", () => {
    const exact = fuzzyScoreText("arc", "Arc");
    const sub = fuzzyScoreText("vsc", "Visual Studio Code");
    const miss = fuzzyScoreText("xyz", "Safari");

    expect(exact).not.toBeNull();
    expect(sub).not.toBeNull();
    expect(miss).toBeNull();
    expect(exact!.score).toBeGreaterThan(sub!.score);
    expect(sub!.matchIndices).toEqual([0, 7, 14]);
  });
});
