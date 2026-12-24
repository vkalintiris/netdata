# Releases as OCI artifacts

`nd-build-release` turns installed trees of the Netdata Agent into one signed release for all platforms.
`components.json` says which files belong to which component, and `release-tree.sh` prepares the tree of a static build.
JSON has no comments, so this file explains `components.json`: change the two together.

## Build a release

The program is part of `src/crates/nd-release` and no package ships it:

```sh
cargo build --release --locked --manifest-path src/crates/Cargo.toml -p nd-release --features builder --bin nd-build-release
```

On each platform:

```sh
packaging/makeself/build-static.sh x86_64 release
nd-build-release archive --tree artifacts/release-tree-x86_64 --platform linux/amd64 --version v2.14.0 --commit "${COMMIT}" --out linux-amd64
```

The first command is the static build with the prefix `/`. It needs what every static build needs, runs `release-tree.sh`,
and makes no installer. For x86_64 it also runs `add-ibm.sh`, which downloads the MQ client of IBM: see "The component `ibm`".
To try the result, use `run-release.sh` in `src/crates/nd-manager/tests`.

The second prints the digest of `linux-amd64/platform.json`, which has the digests of all archives. Hand it to the next job as an
output of this one, and not as a file next to the archives.

Then in one place, with the directories and the digests of all platforms:

```sh
DOCUMENT=$(nd-build-release combine --created "${BUILD_STARTED}" --digest "${AMD64}" --digest "${ARM64}" --digest "${ARMV7}" \
  --previous previous.json --previous-components previous-components.json --out release.json linux-*)
echo "${DOCUMENT#sha256:}  release.json" | sha256sum --check --strict &&
  gpg --local-user "${FINGERPRINT}!" --output release.json.sig --detach-sign release.json
nd-build-release finish --document release.json --document-digest "${DOCUMENT}" --signature release.json.sig \
  --public-key key.asc --fingerprint "${FINGERPRINT}" --out release --archive release.tar linux-*
```

- All steps need the same commit. `combine` compares the commit of all platforms and the definition, and writes both into
  the `annotations` of the document.
- `combine` trusts nothing but the digests, because the signature vouches for all it writes. It unpacks every archive and
  applies the rules of `archive` to the contents. A wrong archive with a matching `platform.json` can only be told by
  the digest that its job reported, so `combine` refuses to go on without.
- `combine` prints the digest of `release.json`. If another job signs it, hand the digest over as an output of the job too,
  and compare it **before** `gpg`: whoever can replace the file in between can have programs of their own signed, and a
  signature that got out cannot be taken back. `finish` compares it again.
- `--previous` is the document of the release before: the last one, stable or nightly, on the way to this commit. Its
  annotation `commit` tells where its definition is: `git show "${ITS_COMMIT}:packaging/oci/components.json"`. The very first
  release has `--first-release` instead. See "When components change".
- `archive` and `combine` list the size of every component on standard error, `combine` with the difference to the release
  before. A directory counts as there with a single file in it, so look at these numbers.
- `--created` orders builds of the same version, so take the start of the pipeline, the same in a repeated job.
- The signature must be binary, over the bytes of the file, and made by the primary key. The `!` after the fingerprint
  says so: without it, gpg takes a subkey if there is one.
- `combine` and `finish` unpack every platform into a temporary directory next to `--out`, which must be on a file system
  with space for one unpacked platform, about 1.5 GB.
- The same input gives the same bytes. Only signatures differ.
- An output that exists is an error, and a step that fails removes what it wrote. Until an output is complete and checked,
  its name ends with `.new`. A step that is killed leaves that, or a directory that ends with `.check`: delete them.
- `--archive` must be in a directory that exists, and outside of `--out`.
- `nd-build-release extract --release release.tar --platform linux/amd64 ... --out FILE` writes the same release with the
  archives of one platform, for systems without a network. It checks the signature and reads the file back too.
- `--partial` accepts missing platforms and digests, and `--secret-key` signs without gpg. Both are for tests. A release that
  was combined with `--partial` says so, and `finish` refuses it without the same option.

## Rules of `components.json`

- `files` has files and directories. A directory ends with `/` and stands for all it holds. The longest entry for a file
  wins, so `netdata` has two files in a directory of `dashboard`.
- A file without a component is an error, and so is an entry without a file. This is how a new plugin gets noticed.
  Never list `plugins.d/`, `conf.d/` or `usr/sbin/` as a directory: nothing in them would be noticed any more.
- A directory is there with one file in it. A file in it that must not get lost needs an entry of its own, such as
  `web/index.html`.
- `absent` has the entries that a platform is built without. If one is there after all, that is an error too. A
  component whose entries are all absent does not exist on that platform.
- Every program in the policy of `nd-manager` must be an entry by its full name. It must be in the tree, or `absent`.
  Programs with `only_from_source` are the opposite: no component has them, and a tree with one of them is refused.
- `install` is `required`, `default`, `manual` or `detected`, which has a list of paths and commands: any one is enough.
- `requires` is for what a component cannot do without. It is installed along, whatever its own `install` says.
- `minimum_manager` is the oldest `netdata` package that can run the release. Raise it with every change of the policy or
  of the document that older managers do not know.
- `oldest_rollback` is the oldest version that can still read the databases after this release has run. More tables or
  more columns in the SQLite databases do no harm, because an older Agent names the columns that it uses and leaves the
  version of the database as it is. Raise it if a column or a table goes away or changes its meaning, and if the files of
  dbengine change. `try.sh` returns to the release before, and looks for its metrics.
  Until the first release, `oldest_rollback` and `minimum_manager` are only placeholders.
- `combine` refuses to lower either of them. Systems skip releases, so the one that raised it may be one they never saw.

### When components change

Systems skip releases, so every release explains what became of all components that any earlier release had. An update
stops with an error if a system has one that is not explained. Two lists do this, and **both only grow**:

- `replaces` of a component has the names of the earlier components that its files come from.
- `retired`, next to `components`, has the names that ended, each with a sentence for administrators: why, or what to use
  now. Such an update removes the component and shows the sentence.

| Change | What to write |
|---|---|
| Rename `a` to `b` | `b` replaces `a` |
| Split a part of `a` off to `b` | `b` replaces `a`, which goes on |
| Split `a` into `b` and `c` | Both replace `a` |
| Merge `a` and `b` into `c`, or `a` into `b` | `c` replaces both, or `b` replaces `a` |
| Move files from `a` to `b` | `b` replaces `a`, which goes on |
| Remove `a` | `retired` has `a` and the names that `a` replaces, except those that another component replaces. Who has one of these gets that component |

- Whoever replaces a component also takes over its `replaces`, without its own name. Nobody follows the names from one
  release to the next.
- Never use a name again for something else.
- Systems see that files moved when a list grows. If `b` replaces `a` already and `a` goes on, no more files can move there
  unnoticed. Give them to a component with a new name.
- `combine` compares with the release before and refuses what breaks these rules, also files that moved while the lists stayed
  the same. One case is left to you: a new entry for something in a directory of another component may be a new file or
  one that moved. `combine` prints a note.
- A new component is installed only where an administrator adds it, also if its `install` is `default`. If it has files of
  an earlier one, it must replace that, or systems lose them without a word. The exceptions are `required` components, and
  those that an installed one requires.
- A `required` component stays `required`, and so must everything that takes files from it. Systems record what was chosen,
  and nobody chose these, so an update would drop them without a word. `combine` refuses this. To make a part of `netdata`
  optional, `nd-manager` must first learn to carry it over.
- A component that another one no longer `requires` goes away where nobody chose it.
- To end a component for one platform only, list its entries as `absent`. Systems of that platform lose it with a message.
- To end a platform, move it from `platforms` to `ended`, a list of names. Its systems stay on the last release that has it,
  and say so.

## Components

They are the native packages of today, without `netdata-` and `netdata-plugin-`, so that an installation with packages can
be converted by name. What the main package depends on or recommends is `default`, and what it suggests is `detected`.
These differ, or need a reason:

| Component | Reason |
|---|---|
| `netdata` | Has what static builds have for systems that lack it: `bin/bash`, `bin/curl` and the CA certificates. `bin/` comes first in `PATH`, so nothing else belongs there. Also has the API description from the directory of the dashboard, because the Agent does not start if that directory is missing |
| `chartsd` | Detected by `ipsec` and `opensipsctl`, which its two collectors need. A user with own `charts.d` modules has to ask for it |
| `pythond` | Detected by `python3`: it uses the Python of the system |
| `systemd-journal` | Detected by the two directories that journald uses |
| `ipmi` | Detected by the devices of a local BMC. For remote ones a user has to ask for it |
| `nfacct` | Default: it also shows connection tracking, for which there is nothing to detect |
| `netflow` | Manual: no package pulls it in today |
| `ip-intel-data` | Manual, but `dem` is a default and requires it, as its package does |
| `ibm` | Manual: no package pulls it in today, and few systems have what it needs. Has the files of `netdata-plugin-ibm` and `netdata-plugin-ibm-libs`. Only for x86_64, because the MQ client in `packaging/vendor` is only for this processor |

`debugfs` has `sensors3.conf` and `go` has `nd-mcp`, as in DEB packages. RPM packages have them elsewhere.

### The component `ibm`

`ibm.d.plugin` is the only program of a release that is not static, because the MQ client of IBM is a set of shared libraries
for glibc. `add-ibm.sh` builds it with the image for packages that has the oldest glibc, 2.28. Do not use a newer image: the
plugin would not start on older distributions. `check-tree.sh` in `.github/scripts/agent-release` finds that.

- The plugin finds the MQ client in `usr/lib/netdata/ibm-mqclient` of its own release. It is the part that the tool of IBM,
  `genmqpkg.sh`, selects for a 64-bit client with TLS. The directories `licenses` and `lap` and the other notices belong to it:
  the license does not let us distribute the client without them.
- `libodbc.so.2` comes from the system, because the ODBC drivers of the administrator belong to that installation of unixODBC. The
  DEB package `netdata` suggests it. Without that, `apt autoremove` would remove it after an upgrade from version 2.
- `nd-manager` asks the loader of the system whether such a plugin can start. If it cannot, `nd-manager add`, `nd-manager update`
  and `nd-manager status` tell why. The Agent runs without the plugin.
- The plugin needs no privileges, so the policy of `nd-manager` does not have it.

## What releases do not have

| | Today in | Reason |
|---|---|---|
| `xenstat`, `freeipmi`, `cups`, `systemd-units` | Native packages only | They need libraries that static builds do not have. `ipmi` replaces `freeipmi`, and `go` has the collector `cups` and the function of `systemd-units` |
| `statsd` plugin, `ebpf-dev` | Nothing, off by default | |
| Units, init scripts, logrotate, updater, uninstaller | Both | The `netdata` package and `nd-manager` do this |
| `/etc/netdata` with `edit-config`, `/var` | Both | Configuration and state are not part of a release |
| Documentation of bash, `bashbug` | Static builds | Nobody needs it |

eBPF is built only for x86_64. ARMv7 lacks `topology-ip-intel-downloader`. There is no release for ARMv6: its static builds have
no Rust, so they have no `nd-manager` that could install one. Such systems stay with version 2.

## What a tree must be like

`nd-build-release archive` checks what clients would refuse or lose: files of other kinds, setuid bits, file capabilities,
files of another owner than the tree itself, links that are absolute, broken, leave the tree or lead to a component that
may not be installed, names that do not fit, programs for another processor, programs and scripts that cannot be executed,
scripts for an interpreter that systems may lack, and `etc`, `var` and `run`.

It cannot see paths that were compiled in. `release-tree.sh` refuses a build for `/opt/netdata`. Programs of a release find
its files by their own place or by what `nd-manager` sets, because the directory of a release has its version in the name.
New programs must do the same: `run-release.sh` reports messages that name other paths.
