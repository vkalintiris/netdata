# OS provided metrics (debugfs.plugin)

`debugfs.plugin` gathers metrics that need elevated rights on Linux systems, mainly from the
`/sys/kernel/debug` folder. [Debugfs](https://docs.kernel.org/filesystems/debugfs.html) exists as an easy way for kernel
developers to make information available to user space.

This plugin
is [external](https://github.com/netdata/netdata/tree/master/src/collectors#collector-architecture-and-terminology),
the netdata daemon spawns it as a long-running independent process.

In detail, it collects metrics from:

- `/sys/kernel/debug/extfrag` (Memory fragmentation index for each order and zone).
- `/sys/kernel/debug/zswap` ([Zswap](https://www.kernel.org/doc/Documentation/vm/zswap.txt) performance statistics).
- `/sys/devices/virtual/powercap` (Power consumption of Intel RAPL zones).
- `/sys/class/hwmon` (Hardware sensors: temperatures, fans, voltages and more). It applies the `sensors.conf` of the
  system, else the one of Netdata.
- The kernel audit subsystem (backlog, lost events and settings).

It also provides the `sensors` Function, which lists the hardware sensors.

## Prerequisites

### Permissions

> No user action required.

The debugfs root directory is accessible only to the root user by default. Netdata
uses [Linux Capabilities](https://man7.org/linux/man-pages/man7/capabilities.7.html) to give the plugin access.
`CAP_DAC_READ_SEARCH` (to read files) and `CAP_AUDIT_CONTROL` (to query the audit subsystem) are added automatically
during installation. If file capabilities are not usable, then the plugin is instead installed with the SUID bit set in
permissions so that it runs as root.

## Metrics

| Metric                                 | Scope              | Dimensions                                              | Units        | Labels          |
|----------------------------------------|--------------------|---------------------------------------------------------|--------------|-----------------|
| mem.numa_node_zone_fragmentation_index | numa node and zone | order0 ... order10                                      | index        | numa_node, zone |
| mem.zswap_pool_compression_ratio       |                    | compression_ratio                                       | ratio        |                 |
| mem.zswap_pool_compressed_size         |                    | compressed_size                                         | bytes        |                 |
| mem.zswap_pool_raw_size                |                    | uncompressed_size                                       | bytes        |                 |
| mem.zswap_rejections                   |                    | compress_poor, kmemcache_fail, alloc_fail, reclaim_fail | rejections/s |                 |
| mem.zswap_pool_limit_hit               |                    | limit                                                   | events/s     |                 |
| mem.zswap_written_back_raw_bytes       |                    | written_back                                            | bytes/s      |                 |
| mem.zswap_same_filled_raw_size         |                    | same_filled                                             | bytes        |                 |
| mem.zswap_duplicate_entry              |                    | duplicate                                               | entries/s    |                 |
| cpu.powercap_intel_rapl_zone           | RAPL zone          | power                                                   | Watts        | zone            |
| cpu.powercap_intel_rapl_subzones       | RAPL zone          | dram, core, uncore                                      | Watts        | zone            |
| audit.backlog                          |                    | used, free                                              | events       |                 |
| audit.backlog_utilization              |                    | utilization                                             | %            |                 |
| audit.lost                             |                    | lost                                                    | events/s     |                 |
| audit.enabled                          |                    | disabled, enabled, immutable                            | state        |                 |
| audit.failure                          |                    | silent, printk, panic                                   | state        |                 |

For the hardware sensors (`system.hw.sensor.*`), see the
[libsensors integration page](/src/collectors/debugfs.plugin/integrations/linux_hardware_sensors_libsensors.md).

## Troubleshooting

To troubleshoot issues with the collector, run the `debugfs.plugin` in the terminal. The output
should give you clues as to why the collector isn't working.

- Navigate to the `plugins.d` directory, usually at `/usr/libexec/netdata/plugins.d/`. If that's not the case on
  your system, open `netdata.conf` and look for the `plugins` setting under `[directories]`.

  ```bash
  cd /usr/libexec/netdata/plugins.d/
  ```

- Switch to the `netdata` user.

  ```bash
  sudo -u netdata -s
  ```

- Run the `debugfs.plugin` to debug the collector:

  ```bash
  ./debugfs.plugin
  ```
