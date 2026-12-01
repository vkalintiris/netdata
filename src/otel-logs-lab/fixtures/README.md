# Fixtures

Answers recorded from the real `otel-logs` plugin will be placed here later.

The plugin's new operations (`rows`, `stats`, `fields`, `suggest`, `record`) do not exist yet. When they do,
a script will record answers from an agent, and the tests will check them with `src/api/validate.ts`. Until
then, the fake plugin in `src/fake/` stands in for the plugin.
