// What both CSV writers of the page (the download, the chart's table) share: the guard against a
// spreadsheet running a cell as a formula. Log values and field names are text chosen by whoever sent them.

const FORMULA_START = /^[=+\-@\t\r]/;

/** The text with a leading apostrophe when a spreadsheet would run it as a formula. */
export function guardFormula(text: string): string {
  return FORMULA_START.test(text) ? `'${text}` : text;
}
