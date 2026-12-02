// What a refused condition's chip says: a short sentence for a user by the refusal's code (the plugin's codes
// as built, `R3-wire.md`), with the plugin's own message kept for the info mark beside it.

const WORDS: Record<string, string> = {
  invalid_regex: 'Not a valid regular expression.',
  invalid_number: 'A comparison needs a number, and this value is not one.',
  unknown_level: 'Not a level: use trace, debug, info, warn, error or fatal.',
  unknown_key: 'This field cannot be used in a condition.',
  operator_not_allowed: 'This field does not take this kind of condition.',
  repeated_condition: 'There is another condition of this kind on this field: keep one.',
  no_values: 'The condition has no value.',
  invalid_id: 'Not a valid id: a trace id has 32 hexadecimal digits, a span id 16.',
  out_of_range: 'A value is too large or too long.',
  condition_not_allowed: 'This condition cannot be used here.',
  invalid_request: 'The condition is not written in a form the agent reads.',
  // Seen on the real plugin (L3a, fixture `refusals`): an empty `contains`, or empty free text.
  empty_term: 'The text to look for is empty.',
  unknown_operator: 'The agent does not know this kind of condition.',
  // A list's start outside the window (seen on `qp` while live, L3d-c): not a condition at all.
  invalid_anchor: 'The place the list starts from is outside the range.',
};

/** The sentence for a refusal's code; a code it does not know gets a neutral sentence. */
export function refusalWords(code: string): string {
  return WORDS[code] ?? 'The agent refused this condition.';
}
