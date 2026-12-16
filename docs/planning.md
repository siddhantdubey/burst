# File-level parallelism

From a Git working directory, preview the exact files Burst will run. `plan` reads the file list and common configuration files locally. It never imports your test code, connects to a worker or provisions a sandbox.

```sh
burst plan
burst plan --json -- python -m pytest -q tests
burst auto -w 4 -- python -m pytest -q tests
burst auto -- node --test
```

Without a command, Burst looks for a single conventional test family. Mixed projects need an explicit command. Each selected file runs in a separate process and a fresh snapshot directory. The index stays tied to the file's position in the sorted list. Failed files appear in `failed_files` in the JSON summary. Use `burst logs ID INDEX` to read one failure.

Burst recognizes the usual [pytest file names](https://docs.pytest.org/en/stable/explanation/goodpractices.html#conventions-for-python-test-discovery) and [Node test patterns](https://nodejs.org/api/test.html#running-tests-from-the-command-line), including TypeScript filenames. The worker needs a compatible runtime and installed dependencies. A local virtual environment on PATH works across snapshot directories. Ignored folders like `node_modules` do not travel with the snapshot.

This is static file discovery. Review the list for custom collectors, shared fixtures, hooks, order dependencies and tests that compete for a database or port. Session fixtures run once per invocation. A file with no tests may return an error even when the full suite passes. For unrecognized commands, complex selectors and some custom settings, Burst preserves the command as one isolated invocation. Use `burst run` to keep ordinary runner semantics in your local checkout.

## Other tools

```sh
burst plan --each 'scenes/**/*.json' -- python3 render.py '{file}'
burst auto --each 'scenes/**/*.json' -w 4 -- python3 render.py '{file}'
burst auto --each 'inputs/*.txt' -- sh -ec 'wc -w < "$1" > "$BURST_OUT/count"' sh '{file}'
```

The shell quotes keep the pattern for Burst to expand against the snapshot. The `{file}` argument becomes the relative filename prefixed by `./`. Pass it as a separate argument. With a shell command, use a positional parameter as shown above. Keep untrusted data out of shell source.

Use `--untracked` to include non-ignored extra inputs, and inspect `burst files --untracked` before sending them to another machine. Set `--pool NAME` to use existing workers. `--boat` creates new paid workers only on execution.
