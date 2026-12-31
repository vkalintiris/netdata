// SPDX-License-Identifier: GPL-3.0-or-later
//! What a scan finds in the trees of real chips, without any configuration.

mod common;

use common::{describe, scan};

fn found(fixture: &str) -> String {
    let (_tree, chips) = scan(fixture, "");
    describe(&chips)
}

#[test]
fn coretemp() {
    assert_eq!(
        found("coretemp.tree"),
        "\
coretemp-isa-0000 [hwmon2 coretemp.0 platform]
  temperature temp1 'Package id 0': input=45 max=80 crit=100 crit_alarm=0
  temperature temp2 'Core 0': input=43 max=80 crit=100 crit_alarm=0
  temperature temp10 'Core 8': input=44
"
    );
}

#[test]
fn k10temp() {
    assert_eq!(
        found("k10temp.tree"),
        "\
k10temp-pci-00c3 [hwmon0 0000:00:18.3 pci]
  temperature temp1 'Tctl': input=52.125
  temperature temp3 'Tccd1': input=49.75
"
    );
}

#[test]
fn nct6775() {
    assert_eq!(
        found("nct6775.tree"),
        "\
nct6798-isa-0290 [hwmon3 nct6775.656 platform]
  voltage in0: input=0.888 min=0 max=1.744 alarm=0
  voltage in1: input=1 min=0 max=0 alarm=1
  fan fan1: input=1180 min=0 alarm=0
  fan fan2: input=0 min=0 alarm=0
  temperature temp1 'SYSTIN': input=34 max=80 alarm=0
  temperature temp7 'PCH_CHIP_TEMP': input=0
  intrusion intrusion0: alarm=1
  intrusion intrusion1: alarm=0
"
    );
}

#[test]
fn drivetemp() {
    assert_eq!(
        found("drivetemp.tree"),
        "\
drivetemp-scsi-0-0 [hwmon1 0:0:0:0 scsi]
  temperature temp1: input=31 min=0 max=60 lcrit=-40 crit=70
"
    );
}

#[test]
fn amdgpu() {
    assert_eq!(
        found("amdgpu.tree"),
        "\
amdgpu-pci-0900 [hwmon4 0000:09:00.0 pci]
  voltage in0 'vddgfx': input=0.768
  fan fan1: input=0 min=0 max=3300
  temperature temp1 'edge': input=41 crit=100 emergency=105
  temperature temp2 'junction': input=45
  power power1 'PPT': average=7 cap=186
"
    );
}

#[test]
fn acpitz() {
    assert_eq!(
        found("acpitz.tree"),
        "\
acpitz-virtual-0 [hwmon0 thermal_zone0 thermal]
  temperature temp1: input=27.8 crit=119
acpitz-acpi-0 [hwmon1 LNXTHERM:00 acpi]
  temperature temp1: input=29.8
"
    );
}

#[test]
fn battery() {
    assert_eq!(
        found("battery.tree"),
        "\
BAT0-acpi-0 [hwmon2 BAT0 power_supply]
  voltage in0: input=12.51
  curr curr1: input=1.25
"
    );
}

#[test]
fn i2c_and_nvme() {
    assert_eq!(
        found("i2c.tree"),
        "\
lm75-i2c-1-48 [hwmon0 1-0048 i2c]
  temperature temp1: input=33.5 max=80 max_alarm=0
jc42-i2c-1-50 [hwmon1 1-0050 i2c]
  temperature temp1: input=36.25 crit=95
nvme-pci-0100 [hwmon10 nvme0 nvme]
  temperature temp1 'Composite': input=38.85 min=-273.15 max=81.85 crit=84.85 alarm=0
"
    );
}

#[test]
fn old_kernel_with_attributes_in_the_device() {
    assert_eq!(
        found("old-kernel.tree"),
        "\
it8712-isa-0228 [it87.552 - -]
  voltage in8: input=3.2
  power power1: input=2.5
  energy energy1: input=12.5
  humidity humidity1: input=41.5
"
    );
}

#[test]
fn kernel_without_the_hwmon_class() {
    assert_eq!(
        found("i2c-only.tree"),
        "\
w83781d-i2c-0-2d [0-002d - -]
  voltage in0: input=1.65
  fan fan1: input=3000
"
    );
}
