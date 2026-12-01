// The fake plugin's switches and the headers that carry them. Kept apart from the fake itself,
// so that the page can name them without bundling the fake.

export const FAKE_HEADERS = {
  scenario: 'x-otel-logs-lab-scenario',
  seed: 'x-otel-logs-lab-seed',
  /** Freezes the fake's clock (milliseconds), so that tests see the same data on every call. */
  now: 'x-otel-logs-lab-now',
  fail: 'x-otel-logs-lab-fail',
} as const;

export const SCENARIOS = ['default', 'small', 'wide', 'slow', 'failing', 'busy'] as const;
export type Scenario = (typeof SCENARIOS)[number];

/** How every call fails, in the `failing` scenario; without one, only continuations fail. */
export const FAIL_KINDS = ['http500', 'unreachable', 'unauthorized', 'forbidden', 'timeout', 'not_json', 'bad_request'] as const;
export type FailKind = (typeof FAIL_KINDS)[number];
