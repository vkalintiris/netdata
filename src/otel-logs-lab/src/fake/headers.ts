// The fake plugin's switches and the headers that carry them. Kept apart from the fake itself,
// so that the page can name them without bundling the fake.

export const FAKE_HEADERS = {
  scenario: 'x-otel-logs-lab-scenario',
  seed: 'x-otel-logs-lab-seed',
  /** Freezes the fake's clock (milliseconds), so that tests see the same data on every call. */
  now: 'x-otel-logs-lab-now',
  fail: 'x-otel-logs-lab-fail',
} as const;

/**
 * `long`: 95 days of 6 services, each file costing 2 ms of server time, so a 90-day count passes the
 * 20-second rule. `live`: 4 services over 6 hours; the first writes every two seconds, half of it warnings
 * and errors. `live-slow`: `live`, each answer taking 3 seconds, slower than live's 2-second pace.
 * `empty`: a node that never received logs. `drift`: answers with an unknown member and a member of the
 * wrong type, as a plugin of another version might send. `old`: 3 services over 24 hours that end five
 * weeks before now, so a relative range is empty. `unreadable-rows`: the data of `small`, where the rows of
 * one file (the second service, the hour before the newest) cannot be read: its rows leave every page,
 * which then holds fewer rows than asked, and each such page names the file (R10).
 */
export const SCENARIOS = ['default', 'small', 'wide', 'slow', 'failing', 'busy', 'empty', 'drift', 'long', 'live', 'live-slow', 'old', 'unreadable-rows'] as const;
export type Scenario = (typeof SCENARIOS)[number];

/** How every call fails, in the `failing` scenario; without one, only continuations fail. */
export const FAIL_KINDS = ['http500', 'handler', 'unreachable', 'unauthorized', 'no_token', 'forbidden', 'timeout', 'not_json', 'bad_request'] as const;
export type FailKind = (typeof FAIL_KINDS)[number];
