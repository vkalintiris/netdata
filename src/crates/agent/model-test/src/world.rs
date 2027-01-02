// SPDX-License-Identifier: GPL-3.0-or-later
use std::sync::{Arc, Weak};

use nd_base::{Algorithm, ChartType, Seconds, SnFlags};
use nd_contexts::{
    Backend, Catalogue, ChartRow, Cloud, ContextRecord, DimensionRow, Identity, Settings, Span,
    Stored, Unreadable, model,
};
use nd_model::{
    Chart, ChartSpec, Collected, Dimension, DimensionSpec, Hooks, Host, HostData, Hosts,
    LabelSource, Labels, collect::Anomalies,
};
use serde_json::Value;
use uuid::Uuid;

use crate::{clock, host_spec};

/// The hosts of a daemon and the contexts of their charts. Nothing is in a database: what the contexts know they saw in the
/// model, and in the engines of the hosts.
pub struct World {
    /// Define hosts here, with [`host_spec`]. Their contexts come by themselves.
    pub hosts: Arc<Hosts>,
    pub contexts: Arc<Catalogue<Chart>>,
}

impl World {
    pub fn new(now: Seconds) -> Self {
        Self::with(now, |_, contexts| Arc::new(contexts))
    }

    /// For a test that has more than contexts above the model: its own hooks, which tell the contexts too. They can keep the
    /// hosts, which are empty still.
    pub fn with(now: Seconds, hooks: impl FnOnce(&Arc<Hosts>, Contexts) -> Arc<dyn Hooks>) -> Self {
        let hosts = Hosts::unconnected(nd_model::Settings::default());
        let database = Box::new(NoDatabase(Arc::downgrade(&hosts)));
        let contexts = Arc::new(Catalogue::new(Settings::default(), database, now));
        let hooks = hooks(&hosts, Contexts(contexts.clone()));
        hosts.connect(hooks).unwrap();
        Self { hosts, contexts }
    }

    /// The hosts, charts and samples that a recorded daemon had: `now`, the `agent` itself and its `hosts`, each with a
    /// `guid`, a `hostname` and `charts`. One of the `hosts` can be the agent (`local`).
    pub fn recorded(spec: &Value) -> Self {
        let now = spec["now"].as_i64().unwrap();
        let world = Self::new(now);
        let own = list(spec, "hosts").find(|host| host["local"] == true);
        let own = own.unwrap_or(&spec["agent"]);
        let described = host_spec(text(own, "guid"), text(own, "hostname"));
        let local = world.hosts.define_localhost(&described, now).unwrap();
        list(own, "charts").for_each(|chart| add_chart(&local, chart, now));
        for host in list(spec, "hosts").filter(|host| host["local"] != true) {
            let described = host_spec(text(host, "guid"), text(host, "hostname"));
            let child = world.hosts.define_host(&described, now).unwrap();
            list(host, "charts").for_each(|chart| add_chart(&child, chart, now));
        }
        world.settle(now);
        world
    }

    /// Lets the contexts take in all that happened, as they do by and by. Their clock is then a second after `now`.
    pub fn settle(&self, now: Seconds) {
        self.contexts.tick(now, Cloud::Unclaimed);
        while self.contexts.work() {}
        self.contexts.tick(now + 1, Cloud::Unclaimed);
    }
}

fn text<'a>(of: &'a Value, key: &str) -> &'a str {
    of[key].as_str().unwrap_or_default()
}

fn list<'a>(of: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> + use<'a> {
    of[key].as_array().into_iter().flatten()
}

fn add_chart(host: &Arc<Host>, of: &Value, now: Seconds) {
    let (type_id, id) = text(of, "id").split_once('.').unwrap();
    let update_every = of["update_every"].as_u64().unwrap() as u32;
    let spec = ChartSpec {
        type_id,
        id,
        name: text(of, "name").split_once('.').unwrap().1,
        title: text(of, "title"),
        units: text(of, "units"),
        family: text(of, "family"),
        context: text(of, "context"),
        plugin: of["plugin"].as_str().unwrap_or("fixture"),
        module: of["module"].as_str().unwrap_or("mod"),
        priority: of["priority"].as_i64().unwrap_or_default() as i32,
        update_every,
        chart_type: match text(of, "type") {
            "area" => ChartType::Area,
            "stacked" => ChartType::Stacked,
            _ => ChartType::Line,
        },
        ..ChartSpec::default()
    };
    let chart = host.define_chart(&spec, now).unwrap();
    chart.change_labels(|labels| {
        for pair in list(of, "labels") {
            let [key, value] = [&pair[0], &pair[1]].map(|part| part.as_str().unwrap());
            labels.set(key, value, LabelSource::AUTO);
        }
    });
    let dimensions: Vec<_> = list(of, "dimensions")
        .map(|of| {
            let spec = DimensionSpec {
                id: text(of, "id"),
                name: text(of, "name"),
                algorithm: match text(of, "algorithm") {
                    "incremental" => Algorithm::Incremental,
                    _ => Algorithm::Absolute,
                },
                hidden: of["hidden"] == true,
                ..DimensionSpec::default()
            };
            chart.define_dimension(&spec, now).unwrap()
        })
        .collect();
    // pairs of row and dimension
    let anomalous: Vec<[Option<u64>; 2]> = list(of, "anomalous")
        .map(|at| [at[0].as_u64(), at[1].as_u64()])
        .collect();
    for (row, values) in list(of, "rows").enumerate() {
        let end = of["first"].as_i64().unwrap() + row as i64 * i64::from(update_every);
        let mut points = chart
            .begin_points(clock(now), update_every, end, end, Anomalies::Child)
            .unwrap();
        for (column, dimension) in dimensions.iter().enumerate() {
            let value = values[column].as_f64().unwrap_or(f64::NAN);
            let flags = match anomalous.contains(&[Some(row as u64), Some(column as u64)]) {
                true => SnFlags::NONE,
                false => SnFlags::NOT_ANOMALOUS,
            };
            let collected = Collected::Integer(value as i64);
            points.store(dimension, collected, value, flags).unwrap();
        }
        points.finish();
    }
}

/// Hooks that tell the contexts what the model does, as the daemon does. Hooks of a test call these for what they do not do
/// themselves.
pub struct Contexts(pub Arc<Catalogue<Chart>>);

impl Hooks for Contexts {
    fn known_chart(&self, host: &Host, id: &str, context: &str) -> Option<Uuid> {
        model::known_chart(host, context, id)
    }
    fn known_dimension(&self, chart: &Chart, id: &str) -> Option<Uuid> {
        model::known_dimension(chart, id)
    }
    fn host_changed(&self, host: &Arc<Host>) {
        if model::host(host).is_none() {
            let identity = Identity {
                hostname: host.info().hostname.clone(),
                node_id: None,
            };
            let contexts = self.0.add_host(host.machine_guid, identity, false);
            model::attach_host(host, contexts);
        }
    }
    fn host_data(&self, host: &Host) -> HostData {
        model::host_data(host)
    }
    fn chart_changed(&self, chart: &Arc<Chart>) {
        model::chart_changed(chart);
    }
    fn chart_removed(&self, chart: &Arc<Chart>) {
        model::chart_removed(chart);
    }
    fn dimension_changed(&self, chart: &Arc<Chart>, dimension: &Arc<Dimension>) {
        model::dimension_changed(chart, dimension);
    }
    fn dimension_removed(&self, chart: &Arc<Chart>, dimension: &Arc<Dimension>, _: bool) {
        model::dimension_removed(chart, dimension);
    }
    fn collect_stored(&self, chart: &Chart, dimensions: &mut dyn Iterator<Item = &Dimension>) {
        model::collect_stored(chart, dimensions);
    }
    fn chart_replicated(&self, chart: &Arc<Chart>) {
        model::chart_replicated(chart);
    }
}

/// It has no rows and forgets what it is given. Samples are found in the engines of the hosts.
struct NoDatabase(Weak<Hosts>);

impl Backend for NoDatabase {
    fn read_contexts(&self, _: &Uuid, _: &mut dyn FnMut(ContextRecord)) -> Result<(), Unreadable> {
        Ok(())
    }
    fn read_charts(&self, _: &Uuid, _: &mut dyn FnMut(ChartRow<'_>)) -> Result<(), Unreadable> {
        Ok(())
    }
    fn read_dimensions(
        &self,
        _: &Uuid,
        _: &mut dyn FnMut(DimensionRow<'_>),
    ) -> Result<(), Unreadable> {
        Ok(())
    }
    fn read_labels(&self, _: &Uuid) -> Result<Labels, Unreadable> {
        Ok(Labels::default())
    }
    fn stored(&self, host: &Uuid, metric: &Uuid) -> Option<Stored> {
        let host = self.0.upgrade()?.by_guid(host)?;
        model::stored(&host.tiers, metric)
    }
    fn forget_samples(&self, _: &Uuid, _: &Uuid) {}
    fn store_context(&self, _: &Uuid, _: &ContextRecord) {}
    fn delete_context(&self, _: &Uuid, _: &str) {}
    fn delete_metric(&self, _: &Uuid) {}
    fn send_updates(&self, _: &Uuid, _: Vec<ContextRecord>, _: u64) {}
    fn send_snapshot(&self, _: &Uuid, _: Vec<ContextRecord>, _: u64) {}
    fn host_surveyed(&self, _: &Uuid) {}
    fn host_retention_changed(&self, _: &Uuid, _: Option<Span>) {}
}
