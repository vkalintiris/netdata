// SPDX-License-Identifier: GPL-3.0-or-later
//! The application files (`statsd.d/*.conf`), which gather metrics into charts.

use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
};

use nd_base::ChartType;
use nd_text::{
    SimplePattern,
    number::str2l,
    split::{Delimiters, split},
};

use crate::chart::{PRIORITY_PRIVATE, chart_id};

/// Which number of a metric a dimension shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Select {
    Events,
    Last,
    Min,
    Max,
    Sum,
    Average,
    Percentile,
    Median,
    Stddev,
}

impl Select {
    fn from_word(word: &[u8]) -> Self {
        match word {
            b"events" => Self::Events,
            b"" | b"last" => Self::Last,
            b"min" => Self::Min,
            b"max" => Self::Max,
            b"sum" => Self::Sum,
            b"average" => Self::Average,
            b"percentile" => Self::Percentile,
            b"median" => Self::Median,
            b"stddev" => Self::Stddev,
            _ => {
                tracing::error!(
                    "STATSD: invalid type '{}', using 'last'",
                    String::from_utf8_lossy(word)
                );
                Self::Last
            }
        }
    }

    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Events => "events",
            Self::Last => "last",
            Self::Min => "min",
            Self::Max => "max",
            Self::Sum => "sum",
            Self::Average => "average",
            Self::Percentile => "percentile",
            Self::Median => "median",
            Self::Stddev => "stddev",
        }
    }
}

/// A `dimension =` line.
#[derive(Debug)]
pub(crate) struct DimensionLine {
    pub name: Vec<u8>,
    pub metric: Vec<u8>,
    pub pattern: Option<SimplePattern>,
    pub select: Select,
    pub multiplier: i32,
    pub divisor: i32,
    pub hidden: bool,
    pub ignore_resets: bool,
}

#[derive(Debug)]
pub(crate) struct ChartLines {
    pub id: String,
    pub name: String,
    pub title: Vec<u8>,
    pub family: Vec<u8>,
    pub context: String,
    pub units: Vec<u8>,
    pub module: String,
    pub priority: i64,
    pub chart_type: ChartType,
    pub dimensions: Vec<DimensionLine>,
}

#[derive(Debug, Default)]
pub(crate) struct App {
    pub name: String,
    pub metrics: Option<SimplePattern>,
    pub private_charts: bool,
    pub gaps: bool,
    pub history: Option<u32>,
    pub dictionary: HashMap<Vec<u8>, Vec<u8>>,
    pub charts: Vec<ChartLines>,
}

/// The applications, in the order their files were read. Where two disagree, the one read first wins.
#[derive(Debug, Default)]
pub struct Apps {
    pub(crate) apps: Vec<App>,
}

const MAX_LINE: usize = 8191;
const MAX_INCLUDE_DEPTH: usize = 8;
const MAX_DIRECTORY_DEPTH: usize = 3;

/// Where the following lines of a file belong. An included file starts from the state of its parent, and leaves it
/// unchanged.
#[derive(Clone, Copy, Default)]
struct State {
    app: Option<usize>,
    chart: Option<usize>,
    dictionary: bool,
}

fn yes(value: &[u8]) -> bool {
    value == b"yes" || value == b"on"
}

/// The `.conf` files of a directory and its subdirectories, sorted, each with its path under the directory.
fn conf_files(dir: &Path, under: &Path, depth: usize, out: &mut BTreeMap<PathBuf, PathBuf>) {
    if depth > MAX_DIRECTORY_DEPTH {
        tracing::error!("CONFIG: max directory depth reached at '{}'", dir.display());
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let relative = under.join(entry.file_name());
        if path.is_dir() {
            conf_files(&path, &relative, depth + 1, out);
        } else if path.extension().is_some_and(|e| e == "conf") && path.is_file() {
            out.insert(relative, path);
        }
    }
}

impl Apps {
    /// Reads `statsd.d` of the user and the stock configuration directories. A user file hides the stock one of the
    /// same name.
    pub fn load(user_config_dir: &Path, stock_config_dir: &Path) -> Self {
        let mut user = BTreeMap::new();
        let mut stock = BTreeMap::new();
        conf_files(
            &user_config_dir.join("statsd.d"),
            Path::new(""),
            0,
            &mut user,
        );
        conf_files(
            &stock_config_dir.join("statsd.d"),
            Path::new(""),
            0,
            &mut stock,
        );
        stock.retain(|name, _| !user.contains_key(name));

        let mut apps = Self::default();
        for path in user.values().chain(stock.values()) {
            apps.read_file(path, stock_config_dir, State::default(), 0);
        }
        apps
    }

    fn read_file(&mut self, path: &Path, stock_dir: &Path, state: State, depth: usize) {
        let data = std::fs::read(path);
        // users edit these files, and editors of Windows may mark them
        let text = data
            .as_deref()
            .map_err(ToString::to_string)
            .and_then(|data| nd_files::users_text(data).map_err(|e| e.to_string()));
        match text {
            Ok(text) => self.read(text, path, stock_dir, state, depth),
            Err(e) => tracing::error!("STATSD: cannot read '{}': {e}", path.display()),
        }
    }

    fn read(&mut self, text: &[u8], path: &Path, stock_dir: &Path, mut state: State, depth: usize) {
        for (number, line) in text.split(|&c| c == b'\n').enumerate() {
            let line = line.get(..MAX_LINE.min(line.len())).unwrap_or_default();
            let line = line.trim_ascii();
            if line.is_empty() || line.starts_with(b"#") {
                continue;
            }
            let bad = |why: &str| {
                tracing::error!(
                    "STATSD: ignoring line {} of '{}': {why}",
                    number + 1,
                    path.display()
                );
            };

            if let Some(rest) = line.strip_prefix(b"include") {
                let rest = rest.trim_ascii();
                if rest.is_empty() || depth >= MAX_INCLUDE_DEPTH {
                    bad("empty or too deep include");
                    continue;
                }
                let name = PathBuf::from(String::from_utf8_lossy(rest).as_ref());
                let included = path
                    .parent()
                    .map_or_else(|| name.clone(), |d| d.join(&name));
                self.read_file(&included, stock_dir, state, depth + 1);
                continue;
            }

            if let Some(section) = line.strip_prefix(b"[").and_then(|s| s.strip_suffix(b"]")) {
                if section == b"app" {
                    self.apps.push(App {
                        name: "unnamed".into(),
                        ..App::default()
                    });
                    state = State {
                        app: Some(self.apps.len() - 1),
                        ..State::default()
                    };
                } else if let Some(app) = state.app.and_then(|i| self.apps.get_mut(i)) {
                    state.dictionary = section == b"dictionary";
                    if state.dictionary {
                        continue;
                    }
                    let id = chart_id(section);
                    if id.is_empty() {
                        bad("chart without an id");
                        state.chart = None;
                        continue;
                    }
                    let stock = path.starts_with(stock_dir);
                    let module = match path.file_name() {
                        Some(file) if stock => file.to_string_lossy().into_owned(),
                        _ => "synthetic_chart".into(),
                    };
                    app.charts.push(ChartLines {
                        name: id.clone(),
                        context: id.clone(),
                        id,
                        title: b"Statsd chart".to_vec(),
                        family: b"overview".to_vec(),
                        units: b"value".to_vec(),
                        module,
                        priority: PRIORITY_PRIVATE,
                        chart_type: ChartType::Line,
                        dimensions: Vec::new(),
                    });
                    state.chart = Some(app.charts.len() - 1);
                } else {
                    bad("[app] is not defined");
                }
                continue;
            }

            let Some(app) = state.app.and_then(|i| self.apps.get_mut(i)) else {
                bad("it is outside all sections");
                continue;
            };
            let Some(equals) = line.iter().position(|&c| c == b'=') else {
                bad("there is no = in it");
                continue;
            };
            let (name, value) = line.split_at(equals);
            let name = name.trim_ascii();
            let value = value.get(1..).unwrap_or_default().trim_ascii();
            if name.is_empty() {
                bad("name is empty");
                continue;
            }
            if value.is_empty() {
                continue;
            }

            if state.dictionary {
                app.dictionary.insert(name.to_vec(), value.to_vec());
                continue;
            }
            match state.chart.and_then(|i| app.charts.get_mut(i)) {
                None => match name {
                    b"name" => app.name = chart_id(value),
                    b"metrics" => app.metrics = Some(SimplePattern::words(value)),
                    b"private charts" => app.private_charts = yes(value),
                    b"gaps when not collected" => app.gaps |= yes(value),
                    b"memory mode" => {}
                    b"history" => {
                        app.history = Some(str2l(value).clamp(5, i64::from(u32::MAX)) as u32)
                    }
                    _ => bad("unknown keyword for the [app] section"),
                },
                Some(chart) => match name {
                    b"name" => chart.name = chart_id(value),
                    b"title" => chart.title = value.to_vec(),
                    b"family" => chart.family = value.to_vec(),
                    b"context" => chart.context = chart_id(value),
                    b"units" => chart.units = value.to_vec(),
                    b"priority" => chart.priority = str2l(value),
                    b"type" => {
                        chart.chart_type = ChartType::from_name(&String::from_utf8_lossy(value));
                    }
                    b"dimension" => match dimension(value, &app.dictionary) {
                        Some(line) => chart.dimensions.push(line),
                        None => bad("dimension without a metric"),
                    },
                    _ => bad("unknown keyword for the chart section"),
                },
            }
        }
        for app in &mut self.apps {
            if app.name.is_empty() {
                app.name = "unnamed".into();
            }
        }
    }
}

/// `[pattern] metric [name [type [multiplier [divisor [options]]]]]`
fn dimension(value: &[u8], dictionary: &HashMap<Vec<u8>, Vec<u8>>) -> Option<DimensionLine> {
    let mut line = value.to_vec();
    let mut words = split(&mut line, Delimiters::Pluginsd, 10).into_iter();
    let mut metric = words.next()?;
    let is_pattern = metric == b"pattern";
    if is_pattern {
        metric = words.next()?;
    }
    if metric.is_empty() {
        return None;
    }
    let mut word = || words.next().unwrap_or_default();
    let mut name = word();
    let select = Select::from_word(word());
    let mut factor = || match word() {
        b"" => 1,
        w => match str2l(w) as i32 {
            0 => 1,
            n => n,
        },
    };
    let multiplier = factor();
    let divisor = factor();
    let options = word();
    let has = |needle: &[u8]| options.windows(needle.len()).any(|w| w == needle);

    // the dictionary renames a plain dimension here, so it has to precede the chart
    if !is_pattern {
        let renamed = if name.is_empty() {
            dictionary.get(metric)
        } else {
            dictionary.get(name)
        };
        if let Some(renamed) = renamed {
            name = renamed;
        }
        if name.is_empty() {
            name = metric;
        }
    }

    Some(DimensionLine {
        name: name.to_vec(),
        metric: metric.to_vec(),
        pattern: is_pattern.then(|| SimplePattern::words(metric)),
        select,
        multiplier,
        divisor,
        hidden: has(b"hidden"),
        ignore_resets: has(b"noreset") || has(b"nooverflow"),
    })
}
