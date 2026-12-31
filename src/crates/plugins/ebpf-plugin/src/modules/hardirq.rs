// SPDX-License-Identifier: GPL-3.0-or-later
//! Time that the kernel spends on hardware interrupts: of each numbered interrupt of a device, and of some that the processor has for
//! itself. The programs run at the tracepoints `irq/irq_handler_entry` and `_exit`, and at those of `irq_vectors`.

use std::{collections::BTreeMap, fs, path::PathBuf};

use aya::maps::{Map, MapError};
use nd_plugin::{ChartDef, Cx, DynChart, DynDim, Env, Failure, Instance, Module, dyn_dim};

use super::softirq::Spent;
use crate::{
    Shared, counters,
    programs::{Opened, Subject, from_sections, unread},
};

const NAME: &str = "hardirq";

/// By the number of the interrupt: the time in microseconds, when the last one began, and in newer files who was running.
const NUMBERED_MAP: &str = "tbl_hardirq";
/// The same for the interrupts of the processor, in the order of [`FIXED`].
const FIXED_MAP: &str = "tbl_hardirq_static";

/// The interrupts of the processor.
const FIXED: [&str; 11] = [
    "apic_thermal",
    "apic_threshold",
    "apic_error",
    "apic_deferred_error",
    "apic_spurious",
    "func_call",
    "func_call_single",
    "reschedule",
    "local_timer",
    "irq_work",
    "x86_platform_ipi",
];

/// The longest name of a dimension, in bytes, as in `system.interrupts`.
const NAME_MAX: usize = 50;

static SUBJECT: Subject<'static> = Subject {
    legacy: NAME,
    legacy_extras: &[],
    core: NAME,
    points: &from_sections,
    processes: None,
};

/// Its dimensions are known only at runtime.
static CHART: ChartDef<()> = ChartDef {
    type_id: "system",
    id: "hardirq_latency",
    context: "system.hardirq_latency",
    family: "interrupts",
    title: "Hardware IRQ latency",
    units: "milliseconds",
    priority: 2900,
    ..ChartDef::STACKED
};

/// Microseconds, as in the kernel.
#[derive(Clone, Debug, Default)]
struct Times {
    fixed: [u64; FIXED.len()],
    numbered: BTreeMap<u32, u64>,
}

/// Where the numbers come from: the kernel, or a test.
trait Source {
    fn times(&mut self) -> Result<Times, Failure>;
}

impl Source for Opened {
    fn times(&mut self) -> Result<Times, Failure> {
        // the values of the newer files have one word more
        let fixed = self.map(FIXED_MAP)?;
        let fixed = either(fixed_times::<3>(fixed), || fixed_times::<2>(fixed));
        let numbered = self.map(NUMBERED_MAP)?;
        let numbered = either(numbered_times::<3>(numbered), || {
            numbered_times::<2>(numbered)
        });
        let mut times = Times {
            numbered: numbered.map_err(unread)?,
            ..Times::default()
        };
        for (time, read) in times.fixed.iter_mut().zip(fixed.map_err(unread)?) {
            *time = read;
        }
        Ok(times)
    }
}

/// `first`, unless the values of the map have another size.
fn either<T>(
    first: Result<T, MapError>,
    second: impl FnOnce() -> Result<T, MapError>,
) -> Result<T, MapError> {
    match first {
        Err(MapError::InvalidValueSize { .. }) => second(),
        first => first,
    }
}

/// The time is the first word of a value.
fn first_word<const N: usize>(value: [u64; N]) -> u64 {
    value.first().copied().unwrap_or(0)
}

fn fixed_times<const N: usize>(map: &Map) -> Result<Vec<u64>, MapError> {
    let entries = counters::array::<N>(map)?;
    Ok(entries.into_iter().map(first_word).collect())
}

fn numbered_times<const N: usize>(map: &Map) -> Result<BTreeMap<u32, u64>, MapError> {
    let entries = counters::hash::<u32, [u64; N]>(map)?;
    let time =
        |(number, copies): (u32, Vec<[u64; N]>)| (number, first_word(counters::sum(copies.iter())));
    Ok(entries.into_iter().map(time).collect())
}

pub fn start(env: &Env<Shared>) -> Result<Box<dyn Module>, Failure> {
    let opened = env.shared().open(NAME, &SUBJECT)?;
    let interrupts = env.host_path("/proc/interrupts");
    with_source(env, Box::new(opened), interrupts)
}

fn with_source(
    env: &Env<Shared>,
    source: Box<dyn Source>,
    interrupts: PathBuf,
) -> Result<Box<dyn Module>, Failure> {
    Ok(Box::new(Running {
        every: env.shared().module(NAME)?.settings.every,
        source,
        interrupts,
        is_unread_logged: false,
        fixed: [Spent::default(); FIXED.len()],
        numbered: BTreeMap::new(),
        chart: env.dynamic(&CHART).chart(Instance::default()),
    }))
}

/// One numbered interrupt.
struct Interrupt {
    /// As in the ids of the dimensions of `system.interrupts`.
    number: String,
    /// Who handles it and the number, as in `system.interrupts`.
    name: String,
    spent: Spent,
    total: u64,
}

impl Interrupt {
    fn new(number: u32) -> Self {
        Self {
            number: number.to_string(),
            name: number.to_string(),
            spent: Spent::default(),
            total: 0,
        }
    }
}

struct Running {
    every: u32,
    source: Box<dyn Source>,
    /// `/proc/interrupts`, which tells who handles a number.
    interrupts: PathBuf,
    is_unread_logged: bool,
    fixed: [Spent; FIXED.len()],
    numbered: BTreeMap<u32, Interrupt>,
    chart: DynChart,
}

impl Running {
    /// The names of the handlers now; drivers come and go, and a number can get another.
    fn names(&mut self) -> BTreeMap<u32, String> {
        match fs::read_to_string(&self.interrupts) {
            Ok(text) => names(&text),
            Err(error) => {
                if !std::mem::replace(&mut self.is_unread_logged, true) {
                    tracing::warn!(
                        "hardirq: interrupts have numbers only, cannot read {}: {error}",
                        self.interrupts.display()
                    );
                }
                BTreeMap::new()
            }
        }
    }
}

impl Module for Running {
    fn every(&self) -> u32 {
        self.every
    }

    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let times = self.source.times()?;
        let mut names = self.names();
        for (number, time) in times.numbered {
            let interrupt = self.numbered.entry(number);
            let interrupt = interrupt.or_insert_with(|| Interrupt::new(number));
            interrupt.total = interrupt.spent.read(time);
            // the last name stays when the driver is gone
            if let Some(name) = names.remove(&number) {
                interrupt.name = name;
            }
        }
        let mut fixed = times.fixed;
        for (time, spent) in fixed.iter_mut().zip(&mut self.fixed) {
            *time = spent.read(*time);
        }
        let fixed = FIXED.into_iter().zip(fixed);
        let fixed = fixed.map(|(name, total)| dimension(name, "", total));
        let numbered = self.numbered.values();
        let numbered = numbered.map(|i| dimension(&i.number, &i.name, i.total));
        self.chart.update(cx, fixed.chain(numbered));
        Ok(())
    }
}

/// The programs count microseconds, the chart shows milliseconds.
fn dimension<'a>(id: &'a str, name: &'a str, microseconds: u64) -> DynDim<'a> {
    dyn_dim(id)
        .named(name)
        .scale(1, 1000)
        .incremental(microseconds)
}

/// The names of the numbered lines of `/proc/interrupts`. After the number come one counter for each processor, the controller, often a
/// number and a trigger (`2-edge`), and then who handles it.
fn names(text: &str) -> BTreeMap<u32, String> {
    let mut lines = text.lines();
    let header = lines.next().unwrap_or_default();
    let processors = header.split_whitespace().count();
    lines.filter_map(|line| name_of(line, processors)).collect()
}

fn name_of(line: &str, processors: usize) -> Option<(u32, String)> {
    let mut words = line.split_whitespace();
    // the first counter may stick to the colon
    let (number, stuck) = words.next()?.split_once(':')?;
    let id: u32 = number.parse().ok()?;
    let counters = processors.saturating_sub(usize::from(!stuck.is_empty()));
    let rest = words.skip(counters + 1);
    let handlers: Vec<&str> = rest.skip_while(|word| is_hardware(word)).collect();
    if handlers.is_empty() {
        return None;
    }
    let mut name = handlers.join("_").replace(':', "_");
    // the number stays, whatever the length of the description
    let mut end = NAME_MAX.saturating_sub(number.len() + 1).min(name.len());
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    name.truncate(end);
    Some((id, format!("{name}_{number}")))
}

/// The number of the interrupt in the hardware, and how it is triggered.
fn is_hardware(word: &str) -> bool {
    let trigger = word.rsplit('-').next().unwrap_or(word);
    word.bytes().all(|byte| byte.is_ascii_digit())
        || ["edge", "level", "fasteoi"]
            .iter()
            .any(|known| trigger.eq_ignore_ascii_case(known))
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, rc::Rc};

    use super::*;
    use crate::test_host::{TestHost, settings};

    #[derive(Clone, Default)]
    struct Numbers(Rc<RefCell<Times>>);

    impl Source for Numbers {
        fn times(&mut self) -> Result<Times, Failure> {
            Ok(self.0.borrow().clone())
        }
    }

    const INTERRUPTS: &str = "      CPU0       CPU1\n\
          0:     5     6   IO-APIC    2-edge      timer\n\
         24:     0     0   PCI-MSIX-0000:00:01.0    0-edge   virtio0-config\n\
         27:     9    10   GICv3     27 Level     arch_timer\n\
         29:1234567890 1   XT-PIC    ehci_hcd:usb1, xhci\n\
         30:     0     0   PCI-MSI\n\
        LOC:     1     2   Local timer interrupts\n";

    #[test]
    fn handlers_by_their_numbers() {
        let names = names(INTERRUPTS);
        let expected = [
            (0, "timer_0"),
            (24, "virtio0-config_24"),
            (27, "arch_timer_27"),
            (29, "ehci_hcd_usb1,_xhci_29"),
        ];
        let got: Vec<_> = names.iter().map(|(n, name)| (*n, name.as_str())).collect();
        assert_eq!(got, expected);
        let long = format!("123: 1 chip {}", "é".repeat(40));
        let (_, name) = name_of(&long, 1).unwrap();
        assert!(name.len() <= NAME_MAX && name.ends_with("é_123"));
    }

    #[test]
    fn fixed_and_numbered_interrupts() {
        let host = TestHost::new(NAME, settings(), "");
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("interrupts");
        fs::write(&path, INTERRUPTS).unwrap();
        let numbers = Numbers::default();
        {
            let mut times = numbers.0.borrow_mut();
            times.fixed[8] = 2000;
            times.numbered = BTreeMap::from([(24, 500), (99, 7)]);
        }
        let mut rig = host.rig(|env| with_source(env, Box::new(numbers.clone()), path.clone()));
        rig.collect().unwrap();
        let chart = rig.recorder.chart("system.hardirq_latency").unwrap();
        assert_eq!(chart.dimensions.len(), FIXED.len() + 2);
        assert_eq!(chart.value("local_timer"), Some(2000));
        assert_eq!(chart.value("apic_thermal"), Some(0));
        let virtio = chart.dimension("24").unwrap();
        assert_eq!(
            (virtio.name.as_str(), virtio.value, virtio.divisor),
            ("virtio0-config_24", Some(500), 1000)
        );
        assert_eq!(chart.dimension("99").unwrap().name, "99");

        // the driver is gone, and a time below zero was added
        fs::write(&path, "CPU0\n").unwrap();
        numbers
            .0
            .borrow_mut()
            .numbered
            .insert(24, 600 + u64::MAX / 1000);
        rig.after(10).unwrap();
        let chart = rig.recorder.chart("system.hardirq_latency").unwrap();
        let virtio = chart.dimension("24").unwrap();
        assert_eq!(
            (virtio.name.as_str(), virtio.value),
            ("virtio0-config_24", Some(600))
        );
    }
}
