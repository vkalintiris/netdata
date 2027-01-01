# Install Netdata on Linux from a Git checkout

To install the latest git version of Netdata, please follow these 2 steps:

1. [Prepare your system](#prepare-your-system)

   Install the required packages on your system.

2. [Install Netdata](#install-netdata)

   Download and install Netdata. You can also update it the same way.

## Prepare your system

Before you begin, make sure that your repo and the repo's submodules are clean from any previous builds and up to date.
Otherwise, [perform a cleanup](/packaging/installer/methods/manual.md#perform-a-cleanup-in-your-netdata-repo)

Use our automatic requirements installer (_no need to be `root`_), which attempts to find the packages that
should be installed on your system to build and run Netdata. It supports a large variety of major Linux distributions
and other operating systems and is regularly tested. You can find this tool [here](https://raw.githubusercontent.com/netdata/netdata/master/packaging/installer/install-required-packages.sh) or run it directly with `bash <(curl -sSL https://raw.githubusercontent.com/netdata/netdata/master/packaging/installer/install-required-packages.sh)`. Otherwise read on for how to get requires packages manually:

- **Alpine** Linux and its derivatives
  - You have to install `bash` yourself, before using the installer.

- **Gentoo** Linux and its derivatives

- **Debian** Linux and its derivatives (including **Ubuntu**, **Mint**)

- **Red Hat Enterprise Linux** and its derivatives (including **Fedora**, **CentOS**, **Amazon Machine Image**)
  - Please note that for RHEL/CentOS you need
      [EPEL](http://www.tecmint.com/how-to-enable-epel-repository-for-rhel-centos-6-5/).

- **SUSE** Linux and its derivatives (including **openSUSE**)

- **SLE12** Must have your system registered with SUSE Customer Center or have the DVD. See
  [#1162](https://github.com/netdata/netdata/issues/1162)

Install the packages for having a **basic Netdata installation** (system monitoring and many applications, without  `mysql` / `mariadb`, `named`, hardware sensors and `SNMP`):

```sh
curl -Ss 'https://raw.githubusercontent.com/netdata/netdata/master/packaging/installer/install-required-packages.sh' >/tmp/install-required-packages.sh && bash /tmp/install-required-packages.sh -i netdata
```

Install all the required packages for **monitoring everything Netdata can monitor**:

```sh
curl -Ss 'https://raw.githubusercontent.com/netdata/netdata/master/packaging/installer/install-required-packages.sh' >/tmp/install-required-packages.sh && bash /tmp/install-required-packages.sh -i netdata-all
```

If the above do not work for you, please [open a github
issue](https://github.com/netdata/netdata/issues/new?title=packages%20installer%20failed&labels=installation%20help&body=The%20experimental%20packages%20installer%20failed.%0A%0AThis%20is%20what%20it%20says:%0A%0A%60%60%60txt%0A%0Aplease%20paste%20your%20screen%20here%0A%0A%60%60%60)
with a copy of the message you get on screen. We are trying to make it work everywhere (this is also why the script
[reports back](https://github.com/netdata/netdata/issues/2054) success or failure for all its runs).

---

This is how to do it by hand:

```sh
# Debian / Ubuntu
apt-get install zlib1g-dev uuid-dev libuv1-dev liblz4-dev libssl-dev libelf-dev libmnl-dev libprotobuf-dev protobuf-compiler gcc g++ make git autoconf autoconf-archive autogen automake pkg-config curl python cmake

# Fedora
dnf install zlib-devel libuuid-devel libuv-devel lz4-devel openssl-devel elfutils-libelf-devel libmnl-devel protobuf-devel protobuf-compiler gcc gcc-c++ make git autoconf autoconf-archive autogen automake pkgconfig curl findutils python cmake

# CentOS / Red Hat Enterprise Linux
yum install autoconf automake curl gcc gcc-c++ git libmnl-devel libuuid-devel openssl-devel libuv-devel lz4-devel elfutils-libelf-devel protobuf protobuf-devel protobuf-compiler make nc pkgconfig python zlib-devel cmake

# openSUSE
zypper install zlib-devel libuuid-devel libuv-devel liblz4-devel libopenssl-devel libelf-devel libmnl-devel protobuf-devel gcc gcc-c++ make git autoconf autoconf-archive autogen automake pkgconfig curl findutils python cmake
```

Once Netdata is compiled, to run it the following packages are required (already installed using the above commands):

|  package  | description                                                                           |
|:---------:|---------------------------------------------------------------------------------------|
| `libuuid` | part of `util-linux` for GUIDs management                                             |
|  `zlib`   | gzip compression for the internal Netdata web server                                  |
|  `libuv`  | Multi-platform support library with a focus on asynchronous I/O, version 1 or greater |

_Netdata will fail to start without the above._

Netdata plugins and various aspects of Netdata can be enabled or benefit when these are installed (they are optional):

|                   package                    | description                                                                                                    |
|:--------------------------------------------:|----------------------------------------------------------------------------------------------------------------|
|                    `bash`                    | for shell plugins and **alert notifications**                                                                  |
|                    `curl`                    | for shell plugins and **alert notifications**                                                                  |
|           `iproute` or `iproute2`            | for monitoring **Linux traffic QoS**<br/>use `iproute2` if `iproute` reports as not available or obsolete      |
|                   `python`                   | for most of the external plugins                                                                               |
|                `python-yaml`                 | used for monitoring **beanstalkd**                                                                             |
|             `python-beanstalkc`              | used for monitoring **beanstalkd**                                                                             |
| `python-mysqldb`<br/>or<br/>`python-pymysql` | used for monitoring **mysql** or **mariadb** databases<br/>`python-mysqldb` is a lot faster and thus preferred |
|                   `nodejs`                   | used for `node.js` plugins for monitoring **named** and **SNMP** devices                                       |
|                 `lm-sensors`                 | for monitoring **hardware sensors**                                                                            |
|                   `libelf`                   | for monitoring kernel-level metrics using eBPF                                                                 |
|                   `libmnl`                   | for collecting netfilter metrics                                                                               |
|                   `netcat`                   | for shell plugins to collect metrics from remote systems                                                       |

_Netdata will greatly benefit if you have the above packages installed, but it will still work without them._

Netdata DB engine can be enabled when these are installed (they are optional):

|  package  | description                                                   |
|:---------:|---------------------------------------------------------------|
| `liblz4`  | Extremely fast compression algorithm, version r129 or greater |
| `openssl` | Cryptography and SSL/TLS toolkit                              |

_Netdata will greatly benefit if you have the above packages installed, but it will still work without them._

Netdata Cloud support may require the following packages to be installed:

|  package   | description                                                                                                                          |
|:----------:|--------------------------------------------------------------------------------------------------------------------------------------|
|  `cmake`   | Needed at build time if you aren't using your distribution's version of libwebsockets or are building on a platform other than Linux |
| `openssl`  | Needed to secure communications with the Netdata Cloud                                                                               |
| `protobuf` | Used for the new Cloud<->Agent binary protocol                                                                                       |

_Netdata will greatly benefit if you have the above packages installed, but it will still work without them._

## Install Netdata

Do this to install and run Netdata:

```sh
# download it - the directory 'netdata' will be created
git clone https://github.com/netdata/netdata.git --depth=100 --recursive
cd netdata

# run script with root privileges to build, install, start Netdata
./netdata-installer.sh
```

- If you don't want to run it straight-away, add `--dont-start-it` option.

- You can also append `--stable-channel` to fetch and install only the official releases from GitHub, instead of the nightly builds.

- If you don't want to install it on the default directories, you can run the installer like this: `./netdata-installer.sh --install-prefix /opt`. This one will install Netdata in `/opt/netdata`.

- If your server does not have access to the internet and you have manually put the installation directory on your server, you will need to pass the option `--disable-go` to the installer. The option will prevent the installer from attempting to download and install `go.d.plugin`.

## Optional parameters to alter your installation

`netdata-installer.sh` accepts a few parameters to customize your installation:

- `--dont-wait`: Enable automated installs by not prompting for permission to install any required packages.
- `--dont-start-it`: Prevent the installer from starting Netdata automatically.
- `--stable-channel`: Automatically update only on the release of new major versions.
- `--nightly-channel`: Automatically update on every new nightly build.
- `--disable-telemetry`: Opt-out of [anonymous statistics](/docs/netdata-agent/configuration/anonymous-telemetry-events.md) we use to make
  Netdata better.
- `--use-system-protobuf`: Use a system-installed copy of `libprotobuf` instead of the bundled copy. Requires the
  system `protobuf` and `protobuf-compiler` development packages to be installed beforehand.
- `--disable-exporting-prometheus-remote-write`: Disable the Prometheus remote write exporting connector.

## The Rust daemon and plugins

Netdata has a second implementation of the daemon, and of its C plugins and helper programs, written in Rust. Two build
options select them, separately:

- `ENABLE_RUST_DAEMON`: the Rust `netdata` and `netdatacli` in place of the C ones.
- `ENABLE_RUST_PLUGINS`: the Rust plugins and helper programs in place of the C ones.

Both are off by default. The published packages and static builds do not have them. Before you switch, read
[How the Rust agent differs from the C agent](/packaging/installer/RUST-DIFFERENCES.md).
On Windows, both options go into the installer: see
[Build the installer with the Rust daemon and plugins](/packaging/windows/WINDOWS_INSTALLER.md#build-the-installer-with-the-rust-daemon-and-plugins).

On Linux, FreeBSD and macOS you need:

- Linux or FreeBSD on x86_64, or macOS 14 or newer on Apple silicon.
- A Rust toolchain, version 1.91 or newer, for example from [rustup](https://rustup.rs), besides the usual build
  dependencies.
- Network access during the build, which downloads Rust crates and other sources.
- For the Rust daemon, the user `netdata`. Other users are not supported.

With the installer, on Linux:

```sh
sudo env NETDATA_CMAKE_OPTIONS="-DENABLE_RUST_DAEMON=On -DENABLE_RUST_PLUGINS=On" ./netdata-installer.sh
```

On FreeBSD, install the [dependencies](/packaging/installer/methods/freebsd.md) and Rust, then run as root:

```sh
env NETDATA_CMAKE_OPTIONS="-DENABLE_RUST_DAEMON=On -DENABLE_RUST_PLUGINS=On" ./netdata-installer.sh
```

On macOS, install the [dependencies](/packaging/installer/methods/macos.md#install-netdata-from-source), Rust and Go 1.27
or newer. The installer does not install Go on macOS: without it, the agent has no `go.d.plugin` and no other Go plugin. Then
give the build your `PATH`, because `sudo` does not keep it:

```sh
sudo env PATH="$PATH" RUSTUP_HOME="$HOME/.rustup" \
  NETDATA_CMAKE_OPTIONS="-DENABLE_RUST_DAEMON=On -DENABLE_RUST_PLUGINS=On -DCMAKE_OSX_DEPLOYMENT_TARGET=14.0" \
  ./netdata-installer.sh --install-no-prefix /usr/local/netdata
```

`RUSTUP_HOME` is necessary only with a Rust toolchain from rustup. The installer does not turn on automatic updates. If you
turn them on, they run as `root` without this variable, so install Rust with Homebrew. An update that finds no Rust toolchain
stops, and the installed agent stays.

To go back to the C agent on macOS, run the installer without these options. Configuration, metrics, alerts and the identity of
the node stay. An agent that you installed with `brew install netdata` uses other directories: this installer does not change
it, and does not take over its data. Stop it first with `brew services stop netdata`.

The build of the Rust programs uses link time optimization, which takes long. `NETDATA_RUST_LTO=Off` in the environment
builds the Rust programs without it.

For a static build (Linux):

```sh
NETDATA_RUST_DAEMON=1 NETDATA_RUST_PLUGINS=1 packaging/makeself/build-static.sh x86_64
```

A static build cannot include the Rust `freeipmi.plugin` and `xenstat.plugin`.

For native DEB and RPM packages, follow
[Build native packages](/packaging/building-native-packages-locally.md), and pass `-e ENABLE_RUST_DAEMON=true` and
`-e ENABLE_RUST_PLUGINS=true` to the builder container. A package with the Rust daemon has no Sentry support.

An update can replace the Rust programs: see [Installations with the Rust daemon](/packaging/installer/UPDATE.md#installations-with-the-rust-daemon).

### Connect node to Netdata Cloud during installation

Unlike the [`kickstart.sh`](/packaging/installer/methods/kickstart.md), the `netdata-installer.sh` script does
not allow you to automatically [connect](/src/claim/README.md) your node to Netdata Cloud immediately after installation.

See the [connect to Netdata Cloud](/src/claim/README.md) doc for details on connecting a node with a manual installation of Netdata.

### 'nonrepresentable section on output' errors

Our current build process unfortunately has some issues when using certain configurations of the `clang` C compiler on Linux.

If the installation fails with errors like `/bin/ld: externaldeps/libwebsockets/libwebsockets.a(context.c.o): relocation R_X86_64_32 against '.rodata.str1.1' can not be used when making a PIE object; recompile with -fPIC`, and you are trying to build with `clang` on Linux, you will need to build Netdata using GCC to get a fully functional install.

In most cases, you can do this by running `CC=gcc ./netdata-installer.sh`.

### Build appears to hang at "Preparing bundled Protobuf"

During a source build, Netdata downloads Protobuf (and, on newer toolchains, its Abseil dependency) from GitHub and compiles it locally. Protobuf is required for Netdata Cloud connectivity, which is always built. On a slow or restricted network this step can appear to hang for a long time, or fail outright.

If you have the system `protobuf` and `protobuf-compiler` development packages installed, build with `--use-system-protobuf` to avoid the download and use your system's copy instead:

```sh
./netdata-installer.sh --use-system-protobuf
```

### Perform a cleanup in your netdata repo

The Netdata repo consist of the main git tree and it's submodules. Either working on a fork or on the main repo you need to make sure that there
are no "leftover" artifacts from previous builds and that your submodules are up to date to the **corresponding checkouts**.

> #### Important: Make sure that you have committed any work in progress, before you proceed the with the clean up instruction below

```sh
git clean -dfx && git submodule foreach 'git clean -dfx' && git submodule update --recursive --init
```

> Note: In previous builds, you may have created artifacts belonging to an another user (e.g root), so you may need to run each of the _git clean_ commands as a sudoer.
