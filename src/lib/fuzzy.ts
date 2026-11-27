export interface FuzzyMatchResult {
  score: number;
  matchIndices: number[];
}

function isWordBoundary(target: string, index: number): boolean {
  if (index === 0) return true;
  const prev = target[index - 1];
  const curr = target[index];
  if (prev === " " || prev === "/" || prev === "-" || prev === "_" || prev === ".") {
    return true;
  }
  return prev === prev.toLowerCase() && curr === curr.toUpperCase() && curr !== curr.toLowerCase();
}

function findBoundaryIndices(cleanQuery: string, target: string): number[] | null {
  const lowerTarget = target.toLowerCase();
  const indices: number[] = [];
  let qi = 0;

  for (let ti = 0; ti < lowerTarget.length && qi < cleanQuery.length; ti += 1) {
    if (lowerTarget[ti] === cleanQuery[qi] && isWordBoundary(target, ti)) {
      indices.push(ti);
      qi += 1;
    }
  }

  return qi === cleanQuery.length ? indices : null;
}

function findGreedyIndices(cleanQuery: string, lowerTarget: string): number[] | null {
  const indices: number[] = [];
  let qi = 0;

  for (let ti = 0; ti < lowerTarget.length && qi < cleanQuery.length; ti += 1) {
    if (lowerTarget[ti] === cleanQuery[qi]) {
      indices.push(ti);
      qi += 1;
    }
  }

  return qi === cleanQuery.length ? indices : null;
}

function scoreIndices(cleanQuery: string, target: string, indices: number[]): number {
  const lowerTarget = target.toLowerCase();
  let score = 0;
  let consecutive = 0;

  for (let k = 0; k < indices.length; k += 1) {
    const ti = indices[k];
    score += 12;
    if (ti === 0) {
      score += 18;
    } else if (isWordBoundary(target, ti)) {
      score += 16;
    }
    if (k > 0 && indices[k - 1] === ti - 1) {
      consecutive += 1;
      score += 10 + consecutive * 3;
    } else {
      consecutive = 0;
    }
  }

  if (lowerTarget === cleanQuery) {
    score += 120;
  } else if (lowerTarget.startsWith(cleanQuery)) {
    score += 65;
  } else if (lowerTarget.includes(cleanQuery)) {
    score += 32;
  }

  score += Math.max(0, 30 - Math.min(30, target.length));
  return score;
}

export function fuzzyScoreText(query: string, target: string): FuzzyMatchResult | null {
  const cleanQuery = query.trim().toLowerCase();
  if (!cleanQuery) {
    return { score: 0, matchIndices: [] };
  }

  const lowerTarget = target.toLowerCase();
  const greedy = findGreedyIndices(cleanQuery, lowerTarget);
  if (!greedy) {
    return null;
  }

  const boundary = findBoundaryIndices(cleanQuery, target);
  const greedyScore = scoreIndices(cleanQuery, target, greedy);
  if (boundary) {
    const boundaryScore = scoreIndices(cleanQuery, target, boundary);
    if (boundaryScore >= greedyScore) {
      return { score: boundaryScore, matchIndices: boundary };
    }
  }

  return { score: greedyScore, matchIndices: greedy };
}
