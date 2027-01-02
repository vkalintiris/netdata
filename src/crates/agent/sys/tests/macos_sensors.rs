// SPDX-License-Identifier: GPL-3.0-or-later
//! The interfaces of Apple without documentation, on this machine. A virtual machine has the functions, but no sensors and no
//! processor of graphics.
#![cfg(target_os = "macos")]

use std::{io, time::Duration};

use nd_sys::macos::{
    hid,
    ioreport::{self, Data, Subscription, Wanted},
    smc::{Format, Key, Smc},
};

#[test]
fn the_controller_answers() {
    let smc = match Smc::open() {
        Ok(smc) => smc,
        Err(error) => {
            assert!(!Smc::exists(), "{error}");
            return;
        }
    };
    let keys = smc.keys(|key| key.0[0] == b'T').unwrap();
    let has_number = |(key, format): &&(Key, Format)| smc.number(*key, *format).is_some();
    assert!(keys.iter().filter(has_number).count() > 5, "{keys:?}");
}

#[test]
fn sensors_answer() {
    for kind in [
        hid::Kind::Temperature,
        hid::Kind::Current,
        hid::Kind::Voltage,
    ] {
        let client = hid::Sensors::open(kind).unwrap();
        let sensors = client.all().unwrap();
        for sensor in &sensors {
            assert!(sensor.registry_id().is_some());
            assert!(sensor.value().is_none_or(f64::is_finite));
        }
        let with_value = sensors.iter().filter(|one| one.value().is_some()).count();
        let named = sensors.iter().filter(|one| one.product().is_some()).count();
        if Smc::exists() {
            assert!(with_value > 0 && named > 0, "{kind:?}");
        }
    }
}

static ENERGY: [Wanted; 1] = [Wanted {
    group: "Energy Model",
    subgroup: None,
    name: "GPU Energy",
    kind: ioreport::Kind::Number,
}];
static NONE: [Wanted; 1] = [Wanted {
    group: "No such group",
    ..ENERGY[0]
}];

#[test]
fn a_channel_counts_and_samples_leave_nothing() {
    // the memory is that of the whole process, and the other tests take some
    nd_test::alone!(|| {
        ioreport::check().unwrap();
        assert!(Subscription::open(&NONE).is_err());
        let mut subscription = match Subscription::open(&ENERGY) {
            Ok(subscription) => subscription,
            Err(error) => {
                assert_eq!(error.kind(), io::ErrorKind::NotFound);
                return;
            }
        };
        assert!(subscription.since_last().unwrap().is_none());
        std::thread::sleep(Duration::from_millis(50));
        let (time, channels) = subscription.since_last().unwrap().unwrap();
        assert!(time >= Duration::from_millis(50));
        let [channel] = &channels[..] else {
            panic!("{channels:?}");
        };
        assert_eq!((channel.name, &*channel.unit), ("GPU Energy", "nJ"));
        assert!(matches!(channel.data, Data::Number(0..)));

        let used = || nd_sys::anonymous_memory().unwrap();
        let mut round = || assert!(subscription.since_last().is_ok());
        (0..100).for_each(|_| round());
        let before = used();
        (0..5000).for_each(|_| round());
        let more = used().saturating_sub(before);
        // a sample that stays each time would be 5 MB and more
        assert!(more < 4 << 20, "{more} bytes more");
    });
}
