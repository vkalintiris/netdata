// SPDX-License-Identifier: GPL-3.0-or-later
//! What `sensors.conf` changes, and which files of it count.

mod common;

use std::fs;
use std::os::unix::fs::symlink;

use common::{configure, describe, scan, sysfs, write};
use hwmon::{Config, ConfigDirs};
use nix::sys::stat::Mode;
use nix::unistd::mkfifo;

const NCT_CONF: &str = r#"
chip "nct6798-*"
    label in0 "Vcore"
    label temp1 "Mainboard"
    label temp7 "temp7"
    compute in0 @*2+in1_input, (@-in1_input)/2
    compute temp1 @+temp1_offset-1, @
    compute fan1 @/0, @
    ignore fan2
    ignore intrusion1
    set in0_min 3.3 * 0.90
"#;

/// The label of temp7 only repeats the name of the feature, so it is none.
#[test]
fn labels_computes_and_ignores() {
    let (_tree, chips) = scan("nct6775.tree", NCT_CONF);
    let fan = "(compute divides by zero, or takes the logarithm of a negative number)";

    assert_eq!(
        describe(&chips),
        format!(
            "\
nct6798-isa-0290 [hwmon3 nct6775.656 platform]
  voltage in0 'Vcore': input=2.776 min=1 max=4.488 alarm=0
  voltage in1: input=1 min=0 max=0 alarm=1
  fan fan1: input={fan} min={fan} alarm=0
  temperature temp1 'Mainboard': input=33 max=79 alarm=0
  temperature temp7: input=0
  intrusion intrusion0: alarm=1
"
        )
    );
}

#[test]
fn a_chip_with_all_sensors_ignored_is_gone() {
    let (_tree, chips) = scan(
        "battery.tree",
        "chip \"BAT0-*\"\nignore in0\nignore curr1\n",
    );
    assert!(chips.is_empty());
}

#[test]
fn bus_statements_name_adapters() {
    let conf = "bus \"i2c-5\" \"SMBus I801 adapter at f040\"\n\
                chip \"lm75-i2c-5-48\"\n    label temp1 \"Inlet\"\n\
                chip \"jc42-i2c-*-50\"\n    label temp1 \"Memory\"\n";
    let (_tree, chips) = scan("i2c.tree", conf);
    let labels: Vec<_> = chips
        .iter()
        .map(|chip| chip.sensors[0].label.as_deref().unwrap_or("-"))
        .collect();

    assert_eq!(labels, ["Inlet", "Memory", "Composite"]);
}

fn label_of_in0(files: &[(&str, &str)]) -> (String, usize) {
    let tree = sysfs("battery.tree");
    let (config, warnings, _files) = configure(files);
    let chips = hwmon::scan(tree.path(), &config).unwrap();
    let label = chips[0].sensors[0].label.clone().unwrap_or_default();
    (label, warnings.len())
}

fn labelled(label: &str) -> String {
    format!("chip \"BAT0-*\"\nlabel in0 {label}")
}

#[test]
fn netdata_files_count_only_without_those_of_the_system() {
    let (user, stock, system) = (labelled("user"), labelled("stock"), labelled("system"));
    let netdata = [
        ("user/sensors3.conf", &*user),
        ("stock/sensors3.conf", &*stock),
    ];

    assert_eq!(label_of_in0(&netdata).0, "user");
    assert_eq!(label_of_in0(&netdata[1..]).0, "stock");
    // Beside the user directory of netdata, as in a static installation.
    assert_eq!(
        label_of_in0(&[("sensors3.conf", &system), netdata[1]]).0,
        "system"
    );

    for file in ["etc/sensors3.conf", "etc/sensors.conf", "etc/sensors.d/own"] {
        let mut files = netdata.to_vec();
        files.push((file, &system));
        assert_eq!(label_of_in0(&files).0, "system", "{file}");
    }

    // An empty sensors.d is a configuration of the system too.
    let mut files = netdata.to_vec();
    files.push(("etc/sensors.d/.hidden", &system));
    assert_eq!(label_of_in0(&files), (String::new(), 0));
}

#[test]
fn drop_ins_follow_the_main_file_in_the_order_of_their_names() {
    let (main, old, a, b) = (
        labelled("main"),
        labelled("old"),
        labelled("a"),
        labelled("b"),
    );

    let files = [("etc/sensors3.conf", &*main), ("etc/sensors.conf", &*old)];
    assert_eq!(label_of_in0(&files).0, "main");
    assert_eq!(label_of_in0(&files[1..]).0, "old");

    let files = [
        ("etc/sensors3.conf", &*main),
        ("etc/sensors.d/20-b", &*b),
        ("etc/sensors.d/10-a", &*a),
        ("etc/sensors.d/.30-hidden", &*old),
        // A directory is passed over.
        ("etc/sensors.d/40-dir/file", &*old),
    ];
    assert_eq!(label_of_in0(&files), ("b".to_owned(), 0));
}

#[test]
fn warnings_tell_file_and_line() {
    let (_config, warnings, root) =
        configure(&[("etc/sensors.d/x.conf", "chip \"a-*\"\nbroken\n")]);
    let expected = format!(
        "{}:2: unknown keyword",
        root.path().join("etc/sensors.d/x.conf").display()
    );
    assert_eq!(
        warnings.iter().map(ToString::to_string).collect::<Vec<_>>(),
        [expected]
    );
}

#[test]
fn a_label_of_the_driver_gives_way_to_the_configuration() {
    let (_tree, chips) = scan(
        "k10temp.tree",
        "chip \"k10temp-pci-00c3\"\nlabel temp3 \"Die 1\"",
    );
    let labels: Vec<_> = chips[0].sensors.iter().map(|s| s.label.clone()).collect();
    assert_eq!(labels, [Some("Tctl".to_owned()), Some("Die 1".to_owned())]);

    // An empty label file is an empty label, as `sensors` has it.
    let tree = sysfs("battery.tree");
    write(&tree.path().join("class/hwmon/hwmon2/in0_label"), "");
    let chips = hwmon::scan(tree.path(), &Default::default()).unwrap();
    assert_eq!(chips[0].sensors[0].label.as_deref(), Some(""));
}

#[test]
fn what_is_no_regular_file_of_a_reasonable_size_is_left_out() {
    let (_config, _warnings, root) = configure(&[]);
    let etc = root.path().join("etc");
    // A FIFO without a writer, a file without an end, and one that is only too large.
    mkfifo(&etc.join("sensors3.conf"), Mode::S_IRUSR | Mode::S_IWUSR).unwrap();
    fs::create_dir(etc.join("sensors.d")).unwrap();
    fs::write(etc.join("sensors.d/large"), vec![b'#'; (1 << 20) + 1]).unwrap();
    fs::write(etc.join("sensors.d/most"), vec![b'#'; 1 << 20]).unwrap();
    let dirs = ConfigDirs {
        system: etc.clone(),
        netdata_user: root.path().join("user"),
        netdata_stock: root.path().join("stock"),
    };
    let messages = |dirs: &ConfigDirs| -> Vec<String> {
        let (_, warnings) = Config::load(dirs);
        warnings.into_iter().map(|w| w.message).collect()
    };

    assert_eq!(
        messages(&dirs),
        [
            "cannot read: not a regular file",
            "cannot read: larger than 1048576 bytes"
        ]
    );

    fs::remove_file(etc.join("sensors3.conf")).unwrap();
    symlink("/dev/zero", etc.join("sensors3.conf")).unwrap();
    assert_eq!(messages(&dirs)[0], "cannot read: not a regular file");

    // The same for netdata's own files.
    fs::remove_file(etc.join("sensors3.conf")).unwrap();
    fs::remove_dir_all(etc.join("sensors.d")).unwrap();
    mkfifo(&root.path().join("user/sensors3.conf"), Mode::S_IRUSR).unwrap();
    assert_eq!(messages(&dirs), ["cannot read: not a regular file"]);
}
