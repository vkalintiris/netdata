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

/** A size in bytes, for words: "812 B", "3.4 KiB", "20.0 MiB". */
export function bytesText(n: number): string {
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(n < 10 * 1024 ? 1 : 0)} KiB`;
  return `${(n / 1024 / 1024).toFixed(1)} MiB`;
}
