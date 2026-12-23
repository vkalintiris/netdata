# Releases of the Netdata Agent as OCI artifacts

`.github/workflows/agent-release.yml` builds, signs and publishes them. Each of its steps is one of these scripts, and runs
on any Linux system with Docker. The comment at the top of a script has its arguments. `lib.sh` is what they share.

| Job | Scripts | Result |
|:----|:--------|:-------|
| `scripts` | `tests/run.sh` | only in pull requests: everything from `plan.sh` to `channel.sh` with made-up trees |
| `plan` | `plan.sh` | what to build, whether to publish it, and the release before it |
| `tree` | `check-tree.sh`, `build-tool.sh`, `archive.sh`, `test-tree.sh` | the archives of one processor, and their digest |
| `combine` | `combine.sh` | `release.json` and its digest |
| `sign` | none: the job has no checkout | `release.json.sig` |
| `finish` | `trusted-key.sh`, `finish.sh` | `release.tar` |
| `manager` | `make-manager.sh`, `test-manager.sh` | `nd-manager` and its packages |
| `try` | `get-release.sh`, `try.sh`, `try-checks.sh` | nothing: it installs the release from a local registry |
| `publish` | `publish.sh`, `read-back.sh`, `read-back-client.sh` | the release under its version |
| `packages` | `upload-packages.sh`, `destinations.py` | the packages in the repositories |
| `channel` | `channel.sh` | the release under `stable` or `nightly`: from here on, systems install it |

## Releases and trials

A run publishes only if all of this is true. Every other run is a trial, which does the same up to `try`, with a key that
`sign` makes for it. The programs of a trial trust only that key.

- It was started with `workflow_dispatch`, by hand or by `release.yml`, in `netdata/netdata`.
- The variable `AGENT_RELEASES_REGISTRY` says where systems find the releases, such as `registry.example.com/netdata/agent`.
- The version is 3 or later. The packages have the name of those of version 2, and replace them. They cannot have a lower
  version themselves, so a trial of version 2 is called `v3.0.0-N-nightly`.

Then `plan.sh` stops the run if one of these is missing:

- `AGENT_RELEASES_STORAGE` says how to write there. `registry` is for a real registry, and needs the secrets
  `AGENT_RELEASES_USER` and `AGENT_RELEASES_PASSWORD`. Everything else is a directory for `rclone`, such as `r2:bucket`,
  which gets plain files. Its web server has to give them out as `https://HOST/v2/...` with the content type that they have.
- `SOURCE` in `src/crates/nd-manager/src/configuration.rs` is that registry.
- There is a release before this one, which `nd-build-release` compares with. Start the very first run by hand with
  `first_release`.

## Again after a failure

Use "Re-run failed jobs". Nothing has to be cleaned up:

- `publish.sh` gives a release its version last, when all files are there. If the version is there with the same document, it
  leaves that one alone. If it is there with another document, it fails: that version is taken, and the next one has to be
  published.
- `channel.sh` never moves a channel to an older version.

Do not start a new run for a version that was published: it would make another document.

## Test the scripts

```sh
.github/scripts/agent-release/install-oras.sh ~/bin
.github/scripts/agent-release/build-tool.sh ~/bin/nd-build-release
PATH=~/bin:$PATH .github/scripts/agent-release/tests/run.sh ~/bin/nd-build-release
```

It needs `rclone` too, and does not reach anything outside this machine except for the images.
