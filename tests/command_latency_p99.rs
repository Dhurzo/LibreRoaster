//! P2-8 (audit 2026-12): command-path latency canary — p99 and max bounds.
//!
//! The STATUS line carries `CommandLatency` (most recent command-processing
//! latency, µs) and `MaxCommandLatency` (peak since startup) — fields 17/18,
//! measured in `drain_commands` (`src/application/tasks.rs`) with
//! `Instant::now()` around `RoasterControl::process_artisan_command`.
//! INSTRUMENTATION.md documents the operational envelope: "Typical values are
//! below 1000 µs for short commands and a few milliseconds under load. A
//! sustained rise or a growing peak is a signal to inspect blocking work,
//! channel pressure, or peripheral contention."
//!
//! Nothing pinned that envelope: a handler could grow blocking work (a
//! synchronous write, an unbounded scan, a formatting blow-up) and the only
//! signal would be a field an operator might never read. This canary measures
//! the exact seam the production drain path measures — same clock
//! (`embassy_time::Instant`), same entry point (`process_artisan_command`) —
//! over a large sample and asserts the documented envelope with generous
//! headroom:
//!
//! - the hot polling path (`READ`, what Artisan sends every second):
//!   p99 < 1 ms;
//! - a mixed-load cycle (handshake, monitoring, manual actuators, markers):
//!   p99 < 5 ms and max < 100 ms.
//!
//! The ceilings are regression tripwires, not absolute budgets: they sit
//! 10-100x above typical host values, so they stay quiet under CI noise while
//! catching any order-of-magnitude regression. No control tick runs, so no
//! time-based safety trap can fire — this measures the command path only,
//! exactly as the latency fields do.
//!
//! Run: cargo test --test command_latency_p99 --features test \
//!      --target x86_64-unknown-linux-gnu

#![cfg(all(test, feature = "test", not(target_arch = "riscv32")))]
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

extern crate alloc;
extern crate std;

use std::boxed::Box;
use std::vec::Vec;

use embassy_time::Instant;

use libreroaster::common::{StubFan, StubHeater};
use libreroaster::config::{ArtisanCommand, TuneCommand};
use libreroaster::control::roaster_control::RoasterControl;
use libreroaster::hardware::sensors::SensorConversionHub;

/// Measured samples per test (after warm-up). p99 of 2000 samples tolerates
/// 20 outliers above the ceiling, so a single scheduling hiccup cannot fail
/// the test — only a sustained slowdown does.
const SAMPLES: usize = 2000;

/// Discarded warm-up samples: the first calls pay one-time initialization
/// (stub construction, first page faults) that would pollute `max`.
const WARMUP: usize = 100;

/// Latency ceilings in microseconds, against INSTRUMENTATION.md's envelope
/// ("< 1000 µs for short commands ... a few milliseconds under load").
const READ_P99_CEILING_US: u64 = 1_000;
const MIXED_P99_CEILING_US: u64 = 5_000;
const MIXED_MAX_CEILING_US: u64 = 100_000;

fn make_control() -> RoasterControl {
    RoasterControl::new(
        Box::new(StubHeater::new()),
        Box::new(StubFan::new()),
        SensorConversionHub::new(),
    )
    .expect("test control should build")
}

/// Measure `SAMPLES` command latencies with the same clock and entry point
/// `drain_commands` uses: `Instant::now()` around
/// `process_artisan_command`, `elapsed().as_micros()`.
///
/// Every command must be accepted (`Ok`) on the fresh stub roaster — a fast
/// rejection would measure the wrong path, so a behavioral drift fails the
/// test loudly instead of silently reporting a lower latency.
fn measure_latencies(
    ctrl: &mut RoasterControl,
    command_at: impl Fn(usize) -> ArtisanCommand,
) -> Vec<u64> {
    for i in 0..WARMUP {
        ctrl.process_artisan_command(command_at(i))
            .expect("warm-up command must be accepted");
    }

    let mut samples = Vec::with_capacity(SAMPLES);
    for i in 0..SAMPLES {
        let command = command_at(i);
        let start = Instant::now();
        let result = ctrl.process_artisan_command(command);
        let latency_us = start.elapsed().as_micros();
        assert!(
            result.is_ok(),
            "command #{i} {command:?} must be accepted on the command path, got {result:?}"
        );
        samples.push(latency_us);
    }
    samples
}

/// Nearest-rank percentile of a sorted slice (p99 of 2000 samples = index
/// 1979, the 20th largest).
fn percentile(sorted: &[u64], percent: usize) -> u64 {
    let index = (sorted.len() - 1) * percent / 100;
    sorted[index]
}

/// The hot path: `READ` is the polling command Artisan sends every second,
/// and the one whose latency the operator watches first.
#[test]
fn read_polling_path_p99_stays_under_one_millisecond() {
    let mut ctrl = make_control();
    let mut samples = measure_latencies(&mut ctrl, |_| ArtisanCommand::ReadStatus);
    samples.sort_unstable();

    let p99 = percentile(&samples, 99);
    let max = samples[samples.len() - 1];
    eprintln!(
        "READ path: p50={} µs, p99={} µs, max={} µs ({} samples)",
        percentile(&samples, 50),
        p99,
        max,
        samples.len()
    );
    assert!(
        p99 < READ_P99_CEILING_US,
        "READ p99 latency {p99} µs exceeds the {READ_P99_CEILING_US} µs ceiling — \
         the polling path grew blocking work"
    );
    // The single worst sample may be a one-off hiccup, but it must still be
    // far below the mixed-load ceiling.
    assert!(
        max < MIXED_P99_CEILING_US,
        "READ max latency {max} µs is pathological for a one-shot poll"
    );
}

/// The mixed-load cycle: handshake (CHAN/UNITS/FILT), streaming, monitoring
/// (READ/STATUS — STATUS is the heaviest single command: the 20-field line),
/// manual actuators (OT1/IO3/UP/DOWN) and the pure markers (CHARGE/DROP),
/// plus TUNE;STATUS. Every command is state-neutral enough to repeat
/// indefinitely without ticks.
#[test]
fn mixed_command_path_p99_and_max_stay_under_load_ceilings() {
    let cycle: &[ArtisanCommand] = &[
        ArtisanCommand::ReadStatus,
        ArtisanCommand::StatusReport,
        ArtisanCommand::Chan(1200),
        ArtisanCommand::Units(false),
        ArtisanCommand::Filt(70),
        ArtisanCommand::SetStreaming(true),
        ArtisanCommand::SetStreaming(false),
        ArtisanCommand::SetHeater(50),
        ArtisanCommand::SetHeater(0),
        ArtisanCommand::SetFanSpeed(40, false),
        ArtisanCommand::SetFanSpeed(0, false),
        ArtisanCommand::IncreaseHeater,
        ArtisanCommand::DecreaseHeater,
        ArtisanCommand::Charge(None),
        ArtisanCommand::Drop,
        ArtisanCommand::Tune(TuneCommand::Status),
    ];

    let mut ctrl = make_control();
    let mut samples = measure_latencies(&mut ctrl, |i| cycle[i % cycle.len()]);
    samples.sort_unstable();

    let p99 = percentile(&samples, 99);
    let max = samples[samples.len() - 1];
    eprintln!(
        "mixed path: p50={} µs, p99={} µs, max={} µs ({} samples)",
        percentile(&samples, 50),
        p99,
        max,
        samples.len()
    );
    assert!(
        p99 < MIXED_P99_CEILING_US,
        "mixed-command p99 latency {p99} µs exceeds the {MIXED_P99_CEILING_US} µs \
         ceiling — the command path grew blocking work under load"
    );
    assert!(
        max < MIXED_MAX_CEILING_US,
        "mixed-command max latency {max} µs exceeds the {MIXED_MAX_CEILING_US} µs \
         ceiling — a rare command path blocks for tens of milliseconds"
    );
}
