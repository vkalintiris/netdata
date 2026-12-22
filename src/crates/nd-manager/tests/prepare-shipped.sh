#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Makes a throwaway virtual machine into the system that tests/shipped.rs checks the policy on. It changes the machine
# for good, so never run it anywhere else.
#
# usage: prepare-shipped.sh PLUGINS BINARIES
#   PLUGINS   a plugins.d directory of a release
#   BINARIES  a directory with the static nd-manager, shipped and nd-run, and the netdata of a static release

set -uo pipefail

plugins=${1:?usage: prepare-shipped.sh PLUGINS BINARIES}
binaries=${2:?usage: prepare-shipped.sh PLUGINS BINARIES}
systemd-detect-virt --vm -q || { echo "this is not a virtual machine" >&2; exit 1; }

note() { echo "prepare: $*"; }

root=/srv/nd
release=${root}/release
id netdata >/dev/null 2>&1 || useradd --system --home-dir /var/lib/netdata --shell /usr/sbin/nologin netdata
id workload >/dev/null 2>&1 || useradd --system --home-dir / --shell /usr/sbin/nologin workload
install -d -o netdata -g netdata -m 0755 /etc/netdata /var/lib/netdata /var/cache/netdata /var/log/netdata /run/netdata
install -d -m 0755 "${root}" "${release}/usr/sbin" "${release}/usr/libexec/netdata"
[ -d "${release}/usr/libexec/netdata/plugins.d" ] || cp -r "${plugins}" "${release}/usr/libexec/netdata/plugins.d"
install -m 0755 "${binaries}/nd-manager" "${release}/nd-manager"
install -m 0755 "${binaries}/shipped" "${release}/usr/sbin/netdata"
chown -R root:root "${root}"
chmod -R u=rwX,go=rX "${release}"

# A user whose processes only privileged programs can look into.
cat > "${root}/workload.py" <<'PY'
import ctypes, os, socket, subprocess, time
libc = ctypes.CDLL(None)
files = [open("/etc/passwd") for _ in range(20)]
while True:
    with open("/var/tmp/workload/data", "wb") as f:
        f.write(os.urandom(4 << 20))
        f.flush()
        os.fsync(f.fileno())
    # Something for each eBPF program to count.
    os.sync()
    os.rename("/var/tmp/workload/data", "/var/tmp/workload/old")
    os.unlink("/var/tmp/workload/old")
    os.path.exists("/var/tmp/workload/missing-%f" % time.monotonic())
    subprocess.run(["true"])
    libc.mount(b"none", b"/nowhere", b"tmpfs", 0, None)
    libc.shmctl(libc.shmget(0, 4096, 0o600), 0, None)
    query = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    query.sendto(b"\x01\x02\x01\x00\x00\x01\x00\x00\x00\x00\x00\x00\x04test\x00\x00\x01\x00\x01", ("127.0.0.1", 53))
    query.close()
    try:
        socket.create_connection(("127.0.0.1", 22), 1).close()
    except OSError:
        pass
    time.sleep(0.2)
PY
install -d -o workload -g workload -m 0700 /var/tmp/workload
systemctl stop nd-workload 2>/dev/null; systemctl reset-failed nd-workload 2>/dev/null
systemd-run -q --unit nd-workload -p User=workload python3 "${root}/workload.py"

# Something like a container: its own network, a link to the host, and a server that listens inside.
if ! systemctl is-active -q nd-box; then
  # Old versions of systemd do not give it the interfaces of its network in /sys.
  systemd-run -q --unit nd-box -p WorkingDirectory=/usr/share unshare --mount --net sh -c \
    'mount -t sysfs sysfs /sys && exec setpriv --reuid workload --clear-groups python3 -m http.server 8123'
  sleep 2
  pid=$(systemctl show --value -p MainPID nd-box)
  ip link add nd-host type veth peer name eth7 netns "${pid}"
  ip link set nd-host up
  nsenter -t "${pid}" -n sh -c 'ip addr add 10.99.0.2/24 dev eth7; ip link set eth7 up; ip link set lo up'
fi

# Something like a virtual machine: an interface of the host that a process of another user has open.
cat > "${root}/tap.py" <<'PY'
import fcntl, struct, time
tap = open("/dev/net/tun", "r+b", buffering=0)
fcntl.ioctl(tap, 0x400454CA, struct.pack("16sH", b"nd-tap", 0x1002))
time.sleep(1 << 30)
PY
if ! systemctl is-active -q nd-vm; then
  ip tuntap add nd-tap mode tap user workload 2>/dev/null
  systemd-run -q --unit nd-vm -p User=workload python3 "${root}/tap.py"
fi
hierarchy=/sys/fs/cgroup
[ -d "${hierarchy}/systemd" ] && hierarchy=/sys/fs/cgroup/systemd # version 1
for unit in nd-box nd-vm; do
  echo "${hierarchy}$(systemctl show --value -p ControlGroup "${unit}")"
done > "${root}/cgroups"

# The name the check of ethtool knows.
ip link show eth0 >/dev/null 2>&1 || ip link property add dev "$(ls /sys/class/net | grep -m1 '^en')" altname eth0

# Above 2, Debian and Ubuntu refuse perf events to CAP_PERFMON and want CAP_SYS_ADMIN.
sysctl -q kernel.perf_event_paranoid=2

if command -v nfacct >/dev/null; then
  modprobe nfnetlink_acct && nfacct add nd-test 2>/dev/null
  iptables -C INPUT -m nfacct --nfacct-name nd-test 2>/dev/null || iptables -I INPUT -m nfacct --nfacct-name nd-test
else
  note "no nfacct"
fi

# Storage for lvs and dmsetup, with a cached volume.
if [ -b /dev/sda ] && command -v lvs >/dev/null && ! vgs nd >/dev/null 2>&1; then
  modprobe dm-cache; modprobe dm-cache-smq
  pvcreate -q -y /dev/sda && vgcreate -q nd /dev/sda && lvcreate -q -y -L 64M -n data nd &&
    lvcreate -q -y --type cache-pool -L 32M -n pool nd && lvconvert -q -y --type cache --cachepool nd/pool nd/data
fi

if command -v nsd-control >/dev/null; then
  [ -s /etc/nsd/nsd_server.key ] || nsd-control-setup >/dev/null 2>&1
  printf 'server:\n  port: 5300\nremote-control:\n  control-enable: yes\n' > /etc/nsd/nsd.conf.d/test.conf
  systemctl restart nsd || note "nsd does not start"
fi
if [ -f /etc/samba/smb.conf ] && ! grep -q 'smbd profiling' /etc/samba/smb.conf; then
  sed -i 's/^\[global\]/[global]\n   smbd profiling level = count/' /etc/samba/smb.conf
  systemctl restart smbd
fi
if command -v fail2ban-client >/dev/null; then
  printf '[sshd]\nenabled = true\nbackend = systemd\n' > /etc/fail2ban/jail.d/test.local
  systemctl restart fail2ban || note "fail2ban does not start"
fi
systemctl start chrony varnish 2>/dev/null

# go.d.plugin: one job for each privilege.
if [ -x "${binaries}/nd-run" ]; then
  install -m 0755 "${binaries}/nd-run" /usr/sbin/nd-run
  getent group nd-mail >/dev/null || groupadd --system nd-mail
  printf -- '-Queue ID-  --Size-- ----Arrival Time----\n-- 5 Kbytes in 3 Requests.\n' > "${root}/mail-queue"
  chgrp nd-mail "${root}/mail-queue" && chmod 0640 "${root}/mail-queue"
  install -g nd-mail -m 2755 "${binaries}/shipped" /usr/sbin/postqueue
  modprobe wireguard && ip link add nd-wg type wireguard 2>/dev/null
  install -d /etc/netdata/go.d
  cat > /etc/netdata/go.d.conf <<'YAML'
enabled: yes
default_run: no
modules:
  nvme: yes
  ping: yes
  postfix: yes
  smbios_memory: yes
  snmp_traps: yes
  wireguard: yes
YAML
  job() { printf 'jobs:\n  - name: test\n%s' "$2" > "/etc/netdata/go.d/$1.conf"; }
  job nvme ''
  job ping $'    hosts: [127.0.0.1]\n    privileged: yes\n'
  job postfix $'    binary_path: /usr/sbin/postqueue\n'
  printf 'jobs:\n  - name: smbios_memory\n' > /etc/netdata/go.d/smbios_memory.conf
  job wireguard ''
  job snmp_traps $'    listen:\n      endpoints:\n        - protocol: udp\n          address: 127.0.0.1\n          port: 162\n    versions: [v2c]\n'
fi
# The eBPF plugins read these from the directories they were built with.
if [ -d "${release}/usr/lib/netdata/conf.d/ebpf.d" ]; then
  ln -sfn "${release}" /opt/netdata
  install -d "${release}/etc" && ln -sfn /etc/netdata "${release}/etc/netdata"
  sed 's/^\( *apps =\| *cgroups =\) no/\1 yes/; /^\[ebpf programs\]/,$ s/= no/= yes/' "${release}/usr/lib/netdata/conf.d/ebpf.d.conf" > /etc/netdata/ebpf.d.conf
fi

# An Agent of its own accord, not under the manager, that tells the eBPF plugins about services. The manager starts its
# stand-in, so this one has another name.
if [ -x "${binaries}/netdata" ]; then
  install -m 0755 "${binaries}/netdata" "${root}/agent"
  # SELinux does not let systemd run what has the label of data.
  command -v chcon >/dev/null && chcon -t bin_t "${root}/agent" 2>/dev/null
  install -d "${root}/agent.conf" "${release}/usr/share/netdata/web"
  install -d "${release}"/var/{lib/netdata/{registry,cloud.d},cache/netdata,log/netdata}
  chown -R netdata: "${release}"/var/*/netdata
  {
    printf '[db]\n  mode = ram\n[ml]\n  enabled = no\n[web]\n  mode = none\n[health]\n  enabled = no\n'
    printf '[directories]\n  config = %s\n[plugins]\n  enable running new plugins = no\n' "${root}/agent.conf"
    printf '  %s = no\n' proc diskspace tc idlejitter statsd profile timex
  } > "${root}/agent.conf/netdata.conf"
  systemctl is-active -q nd-agent || {
    systemctl reset-failed nd-agent 2>/dev/null
    systemd-run -q --unit nd-agent -p User=netdata -E NETDATA_INVOCATION_ID=11111111-2222-3333-4444-555555555555 \
      -E DISABLE_TELEMETRY=1 \
      "${root}/agent" -D -c "${root}/agent.conf/netdata.conf"
  }
  for _ in $(seq 60); do [ -S /run/netdata/cgroups-snapshot.sock ] && break; sleep 1; done
  [ -S /run/netdata/cgroups-snapshot.sock ] || note "the Agent does not start"
fi

# A pipeline that listens on the port, below 1024, that the environment of the service names.
install -d /etc/netdata/otelcol/pipelines /etc/netdata/wmi
cat > /etc/netdata/otelcol.conf <<'EOF'
enabled: yes
modules:
  pipeline: yes
EOF
cat > /etc/netdata/otelcol/pipeline.conf <<'EOF'
jobs:
  - name: test
    config_file: test.yaml
EOF
cat > /etc/netdata/otelcol/pipelines/test.yaml <<'EOF'
receivers:
  syslog:
    protocol: rfc5424
    tcp:
      listen_address: "127.0.0.1:${env:ND_TEST_SERVICE_PORT}"
exporters:
  otlp_grpc:
    endpoint: "127.0.0.1:4317"
    tls: {insecure: true}
service:
  telemetry: {metrics: {level: none}}
  pipelines:
    logs: {receivers: [syslog], exporters: [otlp_grpc]}
EOF
# There is no Windows host here, so this job can only show that the plugin starts and tries.
cat > /etc/netdata/wmi/windows.conf <<'EOF'
jobs:
  - name: test
    host: 127.0.0.1
    username: test
    password: test
    ping: yes
EOF

note "ready"
