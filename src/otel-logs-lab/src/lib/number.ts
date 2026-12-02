// A number as the plugin reads one in a comparison (Rust's `i64`, else a finite `f64`): an optional sign,
// digits with an optional fraction, an optional exponent. No spaces, no hexadecimal, no `_`, no `inf`
// (seen on `qd`, L3c). The condition builder checks a typed value by it; the fake compares by it.

const NUMBER = /^[+-]?(?:\d+\.?\d*|\.\d+)(?:[eE][+-]?\d+)?$/;

/** The value as a number, or `null` when the plugin would not read it as one. */
export function numberOf(v: string): number | null {
  if (!NUMBER.test(v)) return null;
  const n = Number(v);
  return Number.isFinite(n) ? n : null;
}
