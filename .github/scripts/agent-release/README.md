# Releases of the Netdata Agent as OCI artifacts

`.github/workflows/agent-release.yml` builds, signs and publishes them. Each of its steps is one of these scripts, and runs
on any Linux system with Docker. The comment at the top of a script has its arguments. `lib.sh` is what they share.

`packaging/version` decides who starts the workflow. See `.github/scripts/release-kind.sh`.

- Below version 3, `release.yml` starts it by itself, next to the workflows for the old packages, installers and images.
- From version 3 on, `release.yml` starts only `build.yml`. That one calls this workflow and takes the archives and the files
  for systems without a registry from it. It tries them, publishes them, and calls `docker.yml`, which builds the images from
  the release. `packaging.yml` builds nothing.

| Job | Scripts | Result |
|:----|:--------|:-------|
| `scripts` | `tests/run.sh` | only in pull requests: everything from `plan.sh` to `channel.sh` with made-up trees |
| `plan` | `plan.sh` | what to build, whether to publish it, and the release before it |
| `tree` | `check-tree.sh`, `make-tool.sh`, `archive.sh`, `test-tree.sh` | the archives of one processor, and their digest |
| `combine` | `combine.sh` | `release.json` and its digest |
| `sign` | none: the job has no checkout | `release.json.sig` |
| `finish` | `trusted-key.sh`, `finish.sh` | `release.tar`, and `netdata-release-ARCH-VERSION.tar` for systems without a registry |
| `manager` | `make-manager.sh`, `test-manager.sh` | `nd-manager`, its packages, and the archive for other systems |
| `try` | `get-release.sh`, `try.sh`, `try-checks.sh` | nothing: it installs the release from a local registry, and with kickstart without a network |
| `image` | `try-image.sh` | nothing: it builds the Docker images from the release, and starts the regular one |
| `publish` | `publish.sh`, `read-back.sh`, `read-back-client.sh` | the release under its version |
| `packages` | `upload-packages.sh`, `destinations.py` | the packages in the repositories |
| `channel` | `channel.sh` | the release under `stable` or `nightly`: from here on, systems install it |

## Releases and trials

A run publishes only if all of this is true. Every other run is a trial, which does the same up to `try`, with a key that
`sign` makes for it. The programs of a trial trust only that key.

- `build.yml` called it, and `build.yml` was started with `workflow_dispatch`, by hand or by `release.yml`, in
  `netdata/netdata`. When you start this workflow itself, you always get a trial. A release that it published alone would have
  no archives and no images, and its version would be taken.
- The variable `AGENT_RELEASES_REGISTRY` says where systems find the releases, such as `registry.example.com/netdata/agent`.
- The version is 3 or later. The packages have the name of those of version 2, and replace them. They cannot have a lower
  version themselves, so a trial of version 2 is called `v3.0.0-N-nightly`.

`build.yml` fails at its start if it has to publish version 3 or later and one of these two variables is missing:
`AGENT_RELEASES_REGISTRY`, `AGENT_RELEASES_STORAGE`. Then `plan.sh` stops the run if one of these is not so:

- `AGENT_RELEASES_STORAGE` says how to write there. `registry` is for a real registry, and needs the secrets
  `AGENT_RELEASES_USER` and `AGENT_RELEASES_PASSWORD`. Everything else is a directory for `rclone`, such as `r2:bucket`,
  which gets plain files. Its web server has to give them out as `https://HOST/v2/...` with the content type that they have.
- `SOURCE` in `src/crates/nd-manager/src/configuration.rs` is that registry.
- The commit is on `master` or on the branch of a release, such as `v3.0`.
- There is a release before this one, which `nd-build-release` compares with. Start `release.yml` by hand with `first_release`
  for the very first one.

## Before the first release

These protect the key. The scripts cannot check them, because whoever can push a branch can change the scripts there.

1. Make the environment `agent-release`. Allow it only for the branch `master` and the tags `v*`. Reviewers are possible, but then
   somebody has to approve each nightly.
2. Make the secrets of this workflow secrets of that environment. A secret of the repository goes to every branch. `build.yml`
   still has to name each of them, or the jobs here get an empty value. `build.yml` itself signs the list of the downloads
   with `NETDATABOT_PACKAGE_SIGNING_KEY` and writes them with the secrets for R2. As long as it does that without an
   environment, these must stay secrets of the repository too.
3. Try a release with the registry or the storage that is meant, but in another place.
4. Set the variable `AGENT_RELEASES_REGISTRY` last. From then on `release.yml` starts this workflow for each nightly and release
   below version 3 too. Each one is only a trial, and takes hours.

## Again after a failure

Use "Re-run failed jobs". Nothing has to be cleaned up:

- `publish.sh` gives a release its version last, when all files are there. If the version is there with the same document, it
  leaves that one alone. If it is there with another document, it fails: that version is taken, and the next one has to be
  published.
- `channel.sh` never moves a channel to an older version.

This is also so in a run of `build.yml`. "Re-run all jobs", or a new run for a version that was published, would make another
document, so do not do that.

## Try the downloads

`build.yml` does this before it publishes them. With `DOWNLOADS` and `STATIC`, `try.sh` installs what `prepare-artifacts.sh`
made: with kickstart on a system without a network, and with the updater on one with a static installer of version 2.
`get-static.sh` gets that installer.

```sh
.github/scripts/agent-release/get-static.sh static.run
DOWNLOADS=artifacts/r2/latest STATIC=static.run .github/scripts/agent-release/try.sh release.tar files packages keys try
```

## Test the scripts

```sh
.github/scripts/agent-release/install-oras.sh ~/bin
.github/scripts/agent-release/make-tool.sh ~/bin/nd-build-release
PATH=~/bin:$PATH .github/scripts/agent-release/tests/run.sh ~/bin/nd-build-release
```

It needs `rclone` too, and does not reach anything outside this machine except for the images.
