# Test of the store of trained models

Machine learning keeps the trained models in `ml.db`. Two Agents never train the same model, so two running Agents cannot show whether the
store still works. This test gives the store fixed models at a set time and compares, bit by bit, what is loaded and what is in the tables.

```
python3 tests/ml-store/ml_store.py <netdata>
```

`<netdata>` is a binary built with `CMAKE_BUILD_TYPE=Debug`, `ENABLE_ML` and `ENABLE_UNITTESTS` (the default). It takes about 15 seconds and must
not run as root, who can write to a read-only file.

- `netdata -W mlstoretest <directory>` (`src/ml/ml-store-unittest.cc`) plays the calls that it reads. One process is one run of the Agent.
- `ml_store.py` sends the calls. Between them it reads and changes the files: a full, read-only, locked or damaged file, files of older
  releases, rows that no Agent writes, an Agent that is killed.
- `reference.txt` has the output. Of a scenario with more than 300 lines it has a digest: use `--reference <other netdata>` to see what is
  different, or `--print <scenario>`.
- `--seed` and `--count` give other random runs. They need a `--reference`.
- If a change of the store is intended, run it with `--update` and review the difference.
