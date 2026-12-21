export interface Shape { area(): number }
export function classify(x: number, items: number[]): string {
  if (x > 0 && x < 10) return "small";
  else if (x >= 10) return "big";
  for (const i of items) { while (i > 0) { break; } }
  switch (x) {
    case -1: return "m";
    case -2: return "n";
    default: return x < 0 ? "neg" : "zero";
  }
}
const a = (): number => b();
function b(): number { return c(); }
function c(): number { return 1; }
export const d = (): number => a();
export class Store {
  save(x: number): number { return this.check(x); }
  private check(x: number): number { return x; }
}
