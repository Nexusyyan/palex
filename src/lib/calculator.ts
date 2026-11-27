type Token =
  | { type: "number"; value: number }
  | { type: "op"; value: "+" | "-" | "*" | "/" | "%" | "^" }
  | { type: "lparen" }
  | { type: "rparen" };

const ALLOWED_EXPR_RE = /^[0-9+\-*/%^().\s]+$/;
const HAS_OPERATOR_OR_PAREN_RE = /[+\-*/%^()]/;

function tokenize(input: string): Token[] | null {
  const tokens: Token[] = [];
  let i = 0;

  while (i < input.length) {
    const ch = input[i];
    if (ch === " " || ch === "\t") {
      i += 1;
      continue;
    }

    if ((ch >= "0" && ch <= "9") || ch === ".") {
      let end = i;
      let dotCount = 0;
      while (end < input.length) {
        const c = input[end];
        if (c >= "0" && c <= "9") {
          end += 1;
        } else if (c === ".") {
          dotCount += 1;
          if (dotCount > 1) return null;
          end += 1;
        } else {
          break;
        }
      }
      const raw = input.slice(i, end);
      if (raw === ".") return null;
      const value = Number(raw);
      if (!Number.isFinite(value)) return null;
      tokens.push({ type: "number", value });
      i = end;
      continue;
    }

    if (
      ch === "+" ||
      ch === "-" ||
      ch === "*" ||
      ch === "/" ||
      ch === "%" ||
      ch === "^"
    ) {
      tokens.push({ type: "op", value: ch });
      i += 1;
      continue;
    }

    if (ch === "(") {
      tokens.push({ type: "lparen" });
      i += 1;
      continue;
    }

    if (ch === ")") {
      tokens.push({ type: "rparen" });
      i += 1;
      continue;
    }

    return null;
  }

  return tokens;
}

class ExprParser {
  private index = 0;
  private readonly tokens: Token[];

  constructor(tokens: Token[]) {
    this.tokens = tokens;
  }

  private peek(): Token | undefined {
    return this.tokens[this.index];
  }

  private consume(): Token | undefined {
    const token = this.tokens[this.index];
    this.index += 1;
    return token;
  }

  parse(): number | null {
    const value = this.parseAddSub();
    if (value === null || this.index !== this.tokens.length) {
      return null;
    }
    return Number.isFinite(value) ? value : null;
  }

  private parseAddSub(): number | null {
    let left = this.parseMulDiv();
    if (left === null) return null;

    while (true) {
      const next = this.peek();
      if (next?.type === "op" && (next.value === "+" || next.value === "-")) {
        this.consume();
        const right = this.parseMulDiv();
        if (right === null) return null;
        left = next.value === "+" ? left + right : left - right;
      } else {
        break;
      }
    }
    return left;
  }

  private parseMulDiv(): number | null {
    let left = this.parsePower();
    if (left === null) return null;

    while (true) {
      const next = this.peek();
      if (
        next?.type === "op" &&
        (next.value === "*" || next.value === "/" || next.value === "%")
      ) {
        this.consume();
        const right = this.parsePower();
        if (right === null) return null;
        if (next.value === "*") {
          left *= right;
        } else if (next.value === "/") {
          if (right === 0) return null;
          left /= right;
        } else {
          if (right === 0) return null;
          left %= right;
        }
      } else {
        break;
      }
    }
    return left;
  }

  private parsePower(): number | null {
    const base = this.parseUnary();
    if (base === null) return null;

    const next = this.peek();
    if (next?.type === "op" && next.value === "^") {
      this.consume();
      const exponent = this.parsePower();
      if (exponent === null) return null;
      const result = Math.pow(base, exponent);
      return Number.isFinite(result) ? result : null;
    }
    return base;
  }

  private parseUnary(): number | null {
    const next = this.peek();
    if (next?.type === "op" && (next.value === "+" || next.value === "-")) {
      this.consume();
      const operand = this.parseUnary();
      if (operand === null) return null;
      return next.value === "-" ? -operand : operand;
    }
    return this.parsePrimary();
  }

  private parsePrimary(): number | null {
    const next = this.peek();
    if (!next) return null;

    if (next.type === "number") {
      this.consume();
      return next.value;
    }

    if (next.type === "lparen") {
      this.consume();
      const inner = this.parseAddSub();
      if (inner === null) return null;
      const close = this.consume();
      if (close?.type !== "rparen") return null;
      return inner;
    }

    return null;
  }
}

function formatNumber(value: number): string {
  if (Object.is(value, -0)) return "0";
  const rounded = Number(value.toPrecision(12));
  if (Number.isInteger(rounded)) {
    return rounded.toString();
  }
  return String(rounded);
}

export function evaluateCalculator(rawQuery: string): string | null {
  const query = rawQuery.trim();
  if (!query || !ALLOWED_EXPR_RE.test(query) || !HAS_OPERATOR_OR_PAREN_RE.test(query)) {
    return null;
  }

  const tokens = tokenize(query);
  if (!tokens || tokens.length < 2) {
    return null;
  }

  const hasDigit = tokens.some((token) => token.type === "number");
  if (!hasDigit) {
    return null;
  }

  const parser = new ExprParser(tokens);
  const result = parser.parse();
  if (result === null) {
    return null;
  }

  return formatNumber(result);
}
