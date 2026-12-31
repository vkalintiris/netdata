// SPDX-License-Identifier: GPL-3.0-or-later
//! A systemd of its own, on one end of a socket pair.

use super::*;
use crate::table;
use futures::StreamExt;
use tokio::net::UnixStream;
use zbus::connection::Builder;
use zbus::message::Type as MessageType;
use zbus::zvariant::{ObjectPath, Value};
use zbus::{Guid, MessageStream};

/// What the systemd of a test has.
#[derive(Clone, Copy)]
struct Manager {
    units: &'static [(&'static str, &'static str, &'static str)],
    /// The properties that it knows. Older versions lack some.
    knows: &'static [&'static str],
    /// The property that it refuses to tell.
    refuses: &'static str,
}

async fn serve(bus: Connection, manager: Manager) -> zbus::Result<()> {
    let mut messages = MessageStream::from(&bus);
    while let Some(message) = messages.next().await {
        let message = message?;
        let header = message.header();
        if header.message_type() != MessageType::MethodCall {
            continue;
        }
        if header.member().is_some_and(|member| member == "ListUnits") {
            let rows: Vec<_> = manager
                .units
                .iter()
                .enumerate()
                .map(|(i, &(name, active, sub))| {
                    let path = format!("/unit/{i}");
                    (
                        name,
                        name,
                        "loaded",
                        active,
                        sub,
                        "",
                        ObjectPath::try_from(path).unwrap(),
                        0u32,
                        "",
                        ObjectPath::from_static_str_unchecked("/"),
                    )
                })
                .collect();
            bus.reply(&header, &rows).await?;
            continue;
        }
        let body = message.body();
        let (interface, property): (&str, &str) = body.deserialize()?;
        if property == manager.refuses {
            let name = "org.freedesktop.DBus.Error.AccessDenied";
            bus.reply_error(&header, name, &"no").await?;
        } else if !manager.knows.contains(&property) {
            let name = "org.freedesktop.DBus.Error.UnknownProperty";
            bus.reply_error(&header, name, &"unknown").await?;
        } else {
            let value = format!("{}.{property}", interface.rsplit('.').next().unwrap());
            bus.reply(&header, &Value::from(value)).await?;
        }
    }
    Ok(())
}

async fn units_of(manager: Manager) -> Vec<Unit> {
    let (ours, theirs) = UnixStream::pair().unwrap();
    let server = Builder::unix_stream(theirs)
        .server(Guid::generate())
        .unwrap()
        .p2p()
        .build();
    let client = Builder::unix_stream(ours).p2p().build();
    let (server, client) = tokio::join!(server, client);
    let server = tokio::spawn(serve(server.unwrap(), manager));
    let units = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        units(&client.unwrap(), &table::properties()),
    )
    .await
    .unwrap()
    .unwrap();
    server.abort();
    units
}

const EVERYTHING: &[&str] = &[
    "Type",
    "Result",
    "UnitFileState",
    "UnitFilePreset",
    "FreezerState",
];

#[tokio::test]
async fn each_type_is_asked_for_its_properties() {
    let units = units_of(Manager {
        units: &[
            (r"a\x2db.service", "active", "running"),
            ("c.socket", "active", "listening"),
            ("d.target", "active", "active"),
        ],
        knows: EVERYTHING,
        refuses: "",
    })
    .await;

    let of_unit = [
        ("FreezerState", "Unit.FreezerState"),
        ("UnitFilePreset", "Unit.UnitFilePreset"),
        ("UnitFileState", "Unit.UnitFileState"),
    ];
    let with = |own: &[(&'static str, &'static str)]| -> BTreeMap<&str, String> {
        of_unit
            .iter()
            .chain(own)
            .map(|&(name, value)| (name, value.to_string()))
            .collect()
    };
    assert_eq!(units[0].id, "a-b.service");
    assert_eq!(units[0].path, "/unit/0");
    assert_eq!(units[0].job_path, "/");
    assert_eq!(
        units[0].properties,
        with(&[("Result", "Service.Result"), ("Type", "Service.Type")])
    );
    assert_eq!(units[1].properties, with(&[("Result", "Socket.Result")]));
    assert_eq!(units[2].properties, with(&[]));
}

#[tokio::test]
async fn an_old_or_reluctant_systemd_leaves_values_unknown() {
    let units = units_of(Manager {
        units: &[("a.service", "active", "running")],
        knows: &["Type", "Result", "UnitFileState"],
        refuses: "Result",
    })
    .await;
    assert_eq!(
        units[0].properties,
        BTreeMap::from([
            ("Type", "Service.Type".to_string()),
            ("UnitFileState", "Unit.UnitFileState".to_string()),
        ])
    );
}

#[tokio::test]
async fn thousands_of_units() {
    let names: Vec<_> = (0..3000)
        .map(|i| (&*format!("u{i}.service").leak(), "active", "running"))
        .collect();
    let units = units_of(Manager {
        units: names.leak(),
        knows: EVERYTHING,
        refuses: "",
    })
    .await;
    assert_eq!(units.len(), 3000);
    assert!(
        units
            .iter()
            .all(|unit| unit.properties.contains_key("Result"))
    );
}
