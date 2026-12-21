export function classify(x, items) {
  if (x > 0 && x < 10) return "small";
  else if (x >= 10) return "big";
  for (const i of items) { while (i > 0) { break; } }
  switch (x) {
    case -1: return "m";
    case -2: return "n";
    default: return x < 0 ? "neg" : "zero";
  }
}
const a = () => b();
function b() { return c(); }
function c() { return 1; }
export const d = () => a();
export class Store {
  save(x) { return this.check(x); }
  check(x) { return [1, 2].map((y) => y + x); }
  #hidden() { return 0; }
}
