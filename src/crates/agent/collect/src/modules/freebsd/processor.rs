// SPDX-License-Identifier: GPL-3.0-or-later
//! The use of the processors, their temperature and their frequency.

use std::ffi::CString;
use std::io;

use nd_base::Algorithm;
use nd_sys::freebsd::{
    memory::{CpuTimes, counter, cpu_times, processors},
    sysctl,
};

use super::{freebsd_module, sampled};
use crate::{
    ChartDef, Charts, Cx, Devices, Dim, DimensionSpec, DynChart, DynDim, Env, Failure, Instance,
    Module, ModuleDef, Start, Table, Value, dim,
};

pub(super) const CP_TIME: ModuleDef =
    freebsd_module("kern.cp_time", "cp_time", Start::Module(start_total));
pub(super) const CP_TIMES: ModuleDef =
    freebsd_module("kern.cp_times", "cp_times", Start::Module(start_cores));
pub(super) const TEMPERATURE: ModuleDef = freebsd_module(
    "dev.cpu.temperature",
    "cpu_temperature",
    Start::Module(start_temperature),
);
pub(super) const FREQUENCY: ModuleDef = freebsd_module(
    "dev.cpu.0.freq",
    "cpu_frequency",
    Start::Module(start_frequency),
);

static DIMS: &[Dim<CpuTimes>] = &[
    dim("nice").percent_of_incremental(|t: &CpuTimes| t[1].into()),
    dim("system").percent_of_incremental(|t: &CpuTimes| t[2].into()),
    dim("user").percent_of_incremental(|t: &CpuTimes| t[0].into()),
    dim("interrupt").percent_of_incremental(|t: &CpuTimes| t[3].into()),
    dim("idle")
        .hidden()
        .percent_of_incremental(|t: &CpuTimes| t[4].into()),
];

static TOTAL: [ChartDef<CpuTimes>; 1] = [ChartDef {
    type_id: "system",
    id: "cpu",
    family: "cpu",
    title: "Total CPU utilization",
    units: "percentage",
    priority: 100,
    dims: DIMS,
    ..ChartDef::STACKED
}];

static PER_CORE: [ChartDef<CpuTimes>; 1] = [ChartDef {
    type_id: "cpu",
    id: "{}",
    context: "cpu.cpu",
    family: "utilization",
    title: "Core utilization",
    units: "percentage",
    priority: 1000,
    dims: DIMS,
    ..ChartDef::STACKED
}];

fn start_total(env: &Env) -> Result<Box<dyn Module>, Failure> {
    sampled(env, &TOTAL, cpu_times)
}

struct Cores {
    table: Table<CpuTimes>,
    cores: Devices<usize, Charts<CpuTimes>>,
}

fn start_cores(env: &Env) -> Result<Box<dyn Module>, Failure> {
    processors().map_err(Failure::disable)?;
    Ok(Box::new(Cores {
        table: env.table(&PER_CORE),
        cores: Devices::default(),
    }))
}

impl Module for Cores {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let Self { table, cores } = self;
        cores.scan(|cores| {
            for (cpu, times) in processors()?.iter().enumerate() {
                if let Some(times) = times {
                    let new = || table.charts(Instance::new(format!("cpu{cpu}")));
                    cores.visit(&cpu, new).update(cx, times);
                }
            }
            Ok(())
        })
    }
}

static TEMPERATURES: ChartDef<()> = ChartDef {
    type_id: "cpu",
    id: "temperature",
    family: "temperature",
    title: "Core temperature",
    units: "Celsius",
    priority: 1050,
    ..ChartDef::LINE
};

/// The drivers give tenths of a kelvin, with 0 Celsius as 273.1: rounding gives back the whole degrees of the sensor. A
/// sensor without a valid reading gives -1.
fn celsius(deci_kelvin: i32) -> Value {
    if deci_kelvin <= 0 {
        return Value::Gap;
    }
    Value::Is((f64::from(deci_kelvin) / 10.0 - 273.15).round() as i64)
}

/// The sensor of one processor.
struct Sensor {
    name: CString,
    dimension: String,
}

/// One for each number that a processor may have.
fn sensors() -> io::Result<Vec<Sensor>> {
    let numbers = 0..processors()?.len();
    numbers
        .map(|cpu| {
            Ok(Sensor {
                name: CString::new(format!("dev.cpu.{cpu}.temperature"))?,
                dimension: format!("cpu{cpu}.temp"),
            })
        })
        .collect()
}

impl Sensor {
    /// None when the processor has no sensor.
    fn read(&self) -> io::Result<Option<i32>> {
        match sysctl::structure(&self.name) {
            Ok(value) => Ok(Some(value)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }
}

struct Temperature {
    sensors: Vec<Sensor>,
    chart: DynChart,
}

fn start_temperature(env: &Env) -> Result<Box<dyn Module>, Failure> {
    let sensors = sensors().map_err(Failure::disable)?;
    if !sensors.iter().any(|s| matches!(s.read(), Ok(Some(_)))) {
        return Err(Failure::disable("no processor has a temperature"));
    }
    Ok(Box::new(Temperature {
        sensors,
        chart: env.dynamic(&TEMPERATURES).chart(Instance::default()),
    }))
}

impl Module for Temperature {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let values: Vec<_> = self
            .sensors
            .iter()
            .map(|sensor| sensor.read())
            .collect::<io::Result<_>>()?;
        let dims = self
            .sensors
            .iter()
            .zip(values)
            .map(|(sensor, value)| DynDim {
                spec: DimensionSpec {
                    id: &sensor.dimension,
                    name: "",
                    algorithm: Algorithm::Absolute,
                    multiplier: 1,
                    divisor: 1,
                    hidden: false,
                },
                value: value.map_or(Value::Absent, celsius),
            });
        self.chart.update(cx, dims);
        Ok(())
    }
}

/// In MHz.
static FREQUENCIES: [ChartDef<u64>; 1] = [ChartDef {
    type_id: "cpu",
    id: "scaling_cur_freq",
    family: "cpufreq",
    title: "Current CPU Scaling Frequency",
    units: "MHz",
    priority: 1002,
    dims: &[dim("frequency").absolute(|mhz: &u64| frequency(*mhz))],
    ..ChartDef::LINE
}];

/// The kernel says -1 for a frequency that it does not know.
fn frequency(mhz: u64) -> Value {
    match u32::try_from(mhz).map(u32::cast_signed) {
        Ok(mhz @ 1..) => Value::Is(mhz.into()),
        _ => Value::Gap,
    }
}

fn start_frequency(env: &Env) -> Result<Box<dyn Module>, Failure> {
    sampled(env, &FREQUENCIES, || counter(c"dev.cpu.0.freq"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whole_degrees_stay_whole() {
        // 45 and 0 Celsius as the drivers report them
        assert_eq!(celsius(3181), Value::Is(45));
        assert_eq!(celsius(2731), Value::Is(0));
        assert_eq!(celsius(-1), Value::Gap);
    }

    #[test]
    fn an_unknown_frequency_is_a_gap() {
        assert_eq!(frequency(2400), Value::Is(2400));
        assert_eq!(frequency(u64::from(u32::MAX)), Value::Gap);
    }
}
