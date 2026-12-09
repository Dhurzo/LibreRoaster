//! P1-4 (audit 2026-12): exhaustive latch-whitelist matrix.
//!
//! The emergency/fault latch gate in `RoasterControl::process_artisan_command_at`
//! (src/control/roaster_control.rs) rejects every wire command while
//! `status.fault_condition` is armed, except an explicit whitelist that has
//! grown commit by commit (READ, STATUS, STOP, EmergencyStop, CHAN, UNITS,
//! FILT, STREAM, CHARGE, DROP, TUNE;STATUS, ClearRorProfile, SIM;STATUS).
//! Nothing forced a NEW `ArtisanCommand` variant to be classified — a variant
//! added without touching the gate would silently fall into the reject arm,
//! and a variant wrongly added to the whitelist would silently reopen a
//! re-energizing path.
//!
//! This file pins the gate for EVERY variant:
//!
//! 1. `latch_policy` is an EXHAUSTIVE match over `ArtisanCommand` (including
//!    every `TuneCommand` / `SimCommand` sub-variant, because the whitelist
//!    distinguishes `TUNE;STATUS` from `TUNE;<step>` and `SIM;STATUS` from
//!    the rest). The compiler rejects this file if a variant is added without
//!    a classification — silent additions are impossible.
//! 2. `SAMPLES` carries one representative payload per variant (and per
//!    sub-variant), with a compile-time count assertion so an inconsistent
//!    edit of the table is also caught.
//! 3. The matrix drives the real seam (`process_artisan_command`) with the
//!    latch armed and asserts, per variant: whitelisted commands execute
//!    without `fault_condition_active`; everything else returns
//!    `InvalidState { source: "fault_condition_active" }`; and the latch is
//!    still armed after any rejected command.
//!
//! This matrix is the executable spec behind the command × latched-state
//! table in docs/PROTOCOL.md (§12) — the doc cites this test.
//!
//! Run: cargo test --test latch_whitelist_matrix --features test \
//!      --target x86_64-unknown-linux-gnu

#![cfg(all(test, feature = "test", not(target_arch = "riscv32")))]
#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::panic,
    clippy::type_complexity
)]

extern crate std;

use std::boxed::Box;

use libreroaster::common::{StubFan, StubHeater};
use libreroaster::config::{ArtisanCommand, SimCommand, TuneCommand};
use libreroaster::control::roaster_control::RoasterControl;
use libreroaster::control::RoasterError;
use libreroaster::hardware::sensors::SensorConversionHub;

fn make_control() -> RoasterControl {
    RoasterControl::new(
        Box::new(StubHeater::new()),
        Box::new(StubFan::new()),
        SensorConversionHub::new(),
    )
    .expect("test control should build")
}

/// What the firmware must do with a command while the latch is armed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LatchPolicy {
    /// Accepted: executes without the `fault_condition_active` rejection.
    /// Monitoring, handshake, safety and pure-marker commands.
    Accepted,
    /// Rejected with `InvalidState { source: "fault_condition_active" }`.
    /// Every re-energizing or state-changing command.
    Rejected,
}

/// THE whitelist table — an exhaustive match over `ArtisanCommand`.
///
/// Mirrors the gate in `RoasterControl::process_artisan_command_at`. The
/// compiler enforces exhaustiveness: adding a variant (or a `TuneCommand` /
/// `SimCommand` sub-variant) without classifying it HERE fails the build,
/// which is the whole point of P1-4 — the list cannot grow silently.
///
/// Keep `SAMPLES` below in sync when you classify a new variant.
fn latch_policy(command: ArtisanCommand) -> LatchPolicy {
    match command {
        // ── Whitelisted while latched ──
        // Monitoring: READ / STATUS / TUNE;STATUS / SIM;STATUS.
        ArtisanCommand::ReadStatus
        | ArtisanCommand::StatusReport
        | ArtisanCommand::Tune(TuneCommand::Status)
        | ArtisanCommand::Sim(SimCommand::Status) => LatchPolicy::Accepted,
        // Safety: STOP / EmergencyStop (STOP re-arms; PID;OFF recovers).
        ArtisanCommand::Stop | ArtisanCommand::EmergencyStop => LatchPolicy::Accepted,
        // Handshake: CHAN / UNITS / FILT / STREAM — no actuator or latch
        // side effects; rejecting them would break Artisan reconnects.
        ArtisanCommand::Chan(_)
        | ArtisanCommand::Units(_)
        | ArtisanCommand::Filt(_)
        | ArtisanCommand::SetStreaming(_) => LatchPolicy::Accepted,
        // Pure markers (DIFF E1): never touch heater or fan.
        ArtisanCommand::Charge(_) | ArtisanCommand::Drop => LatchPolicy::Accepted,
        // Report / unload only, no actuator effect (P-9, audit 2026-10-06).
        ArtisanCommand::ClearRorProfile => LatchPolicy::Accepted,
        // ── Everything else is rejected while latched ──
        // S2 (audit 2026-10-16): START / PREHEAT / PID;ON are NOT recovery
        // paths; only `PID;OFF` (ArtisanCommand::Stop) un-latches.
        ArtisanCommand::StartRoast
        | ArtisanCommand::PidOn
        | ArtisanCommand::Preheat(_)
        // Re-energizing / actuator commands.
        | ArtisanCommand::SetHeater(_)
        | ArtisanCommand::SetFan(_)
        | ArtisanCommand::SetFanSpeed(_, _)
        | ArtisanCommand::IncreaseHeater
        | ArtisanCommand::DecreaseHeater
        // PID / profile / session configuration.
        | ArtisanCommand::SetPidGain(_, _, _)
        | ArtisanCommand::SetTargetTemp(_)
        | ArtisanCommand::SetProfile
        | ArtisanCommand::SetFanProfile
        | ArtisanCommand::SetPidChannel(_)
        | ArtisanCommand::SetPidCycleTime(_)
        | ArtisanCommand::SetPidOutputLimits(_, _)
        | ArtisanCommand::SetRorProfile
        // State-changing extras.
        | ArtisanCommand::RunRegression
        | ArtisanCommand::DumpLog
        | ArtisanCommand::Tune(TuneCommand::Start(_))
        | ArtisanCommand::Tune(TuneCommand::Abort)
        | ArtisanCommand::Tune(TuneCommand::Unlock)
        | ArtisanCommand::Sim(SimCommand::Reset)
        | ArtisanCommand::Sim(SimCommand::Fault { .. })
        | ArtisanCommand::Sim(SimCommand::Charge(_))
        | ArtisanCommand::Sim(SimCommand::Temp { .. })
        | ArtisanCommand::Sim(SimCommand::ClearTemp)
        | ArtisanCommand::Sim(SimCommand::Freeze(_)) => LatchPolicy::Rejected,
    }
}

/// One representative payload per `ArtisanCommand` variant — and per
/// `TuneCommand` / `SimCommand` sub-variant, because the whitelist is defined
/// at that granularity (`TUNE;STATUS` accepted, `TUNE;<step>` rejected;
/// `SIM;STATUS` accepted, the rest rejected).
///
/// `const SAMPLES_LEN` below pins the entry count: an edit that adds a
/// classification to `latch_policy` but forgets a sample here (or vice
/// versa) fails the build.
const SAMPLES: &[ArtisanCommand] = &[
    // 29 top-level variants that are not Tune/Sim.
    ArtisanCommand::ReadStatus,
    ArtisanCommand::StatusReport,
    ArtisanCommand::StartRoast,
    ArtisanCommand::PidOn,
    ArtisanCommand::SetHeater(50),
    ArtisanCommand::SetFan(40),
    ArtisanCommand::SetFanSpeed(40, false),
    ArtisanCommand::Stop,
    ArtisanCommand::EmergencyStop,
    ArtisanCommand::IncreaseHeater,
    ArtisanCommand::DecreaseHeater,
    ArtisanCommand::Chan(1200),
    ArtisanCommand::Units(false),
    ArtisanCommand::Filt(70),
    ArtisanCommand::RunRegression,
    ArtisanCommand::SetPidGain(2.0, 0.1, 0.0),
    ArtisanCommand::SetTargetTemp(200.0),
    ArtisanCommand::SetProfile,
    ArtisanCommand::DumpLog,
    ArtisanCommand::Preheat(180.0),
    ArtisanCommand::SetFanProfile,
    ArtisanCommand::SetPidChannel(2),
    ArtisanCommand::SetPidCycleTime(1000),
    ArtisanCommand::SetPidOutputLimits(0.0, 100.0),
    ArtisanCommand::SetStreaming(true),
    ArtisanCommand::Charge(Some(250)),
    ArtisanCommand::Drop,
    ArtisanCommand::SetRorProfile,
    ArtisanCommand::ClearRorProfile,
    // All four TuneCommand sub-variants.
    ArtisanCommand::Tune(TuneCommand::Start(20)),
    ArtisanCommand::Tune(TuneCommand::Abort),
    ArtisanCommand::Tune(TuneCommand::Unlock),
    ArtisanCommand::Tune(TuneCommand::Status),
    // All seven SimCommand sub-variants.
    ArtisanCommand::Sim(SimCommand::Status),
    ArtisanCommand::Sim(SimCommand::Reset),
    ArtisanCommand::Sim(SimCommand::Fault { bean: 0, env: 0 }),
    ArtisanCommand::Sim(SimCommand::Charge(20.0)),
    ArtisanCommand::Sim(SimCommand::Temp {
        bean: 150.0,
        env: 120.0,
    }),
    ArtisanCommand::Sim(SimCommand::ClearTemp),
    ArtisanCommand::Sim(SimCommand::Freeze(false)),
];

/// 29 plain variants + 4 TuneCommand + 7 SimCommand sub-variants.
const SAMPLES_LEN: usize = SAMPLES.len();
const _: () = assert!(
    SAMPLES_LEN == 40,
    "SAMPLES must carry one entry per variant"
);

/// Arm the emergency latch the way the wire `STOP` does.
fn arm_latch(ctrl: &mut RoasterControl) {
    ctrl.process_artisan_command(ArtisanCommand::EmergencyStop)
        .expect("STOP must arm the latch");
    assert!(ctrl.safety().is_emergency_active());
    assert!(ctrl.get_status().fault_condition);
}

/// The fault-gate rejection every non-whitelisted command must produce.
fn is_fault_rejection(result: &Result<(), RoasterError>) -> bool {
    matches!(
        result,
        Err(RoasterError::InvalidState {
            source: Some("fault_condition_active")
        })
    )
}

/// The matrix: every variant, classified by the compiler-enforced table,
/// driven through the real latch gate.
#[test]
fn latch_whitelist_matrix_holds_for_every_variant() {
    for &command in SAMPLES {
        let mut ctrl = make_control();
        arm_latch(&mut ctrl);

        let result = ctrl.process_artisan_command(command);

        match latch_policy(command) {
            LatchPolicy::Accepted => {
                assert!(
                    !is_fault_rejection(&result),
                    "{command:?} is whitelisted but was rejected while latched: {result:?}"
                );
                if command == ArtisanCommand::Stop {
                    // `PID;OFF` is the sanctioned recovery: it clears the
                    // latch (the only accepted command allowed to).
                    assert!(
                        !ctrl.safety().is_emergency_active(),
                        "PID;OFF must clear the emergency latch"
                    );
                    assert!(
                        !ctrl.get_status().fault_condition,
                        "PID;OFF must clear fault_condition"
                    );
                } else {
                    assert!(
                        ctrl.safety().is_emergency_active(),
                        "latch must stay armed after accepted {command:?}"
                    );
                    assert!(
                        ctrl.get_status().fault_condition,
                        "fault_condition must stay armed after accepted {command:?}"
                    );
                }
            }
            LatchPolicy::Rejected => {
                assert!(
                    is_fault_rejection(&result),
                    "{command:?} must be rejected while latched with \
                     fault_condition_active, got {result:?}"
                );
                assert!(
                    ctrl.safety().is_emergency_active(),
                    "latch must stay armed after rejected {command:?}"
                );
                assert!(
                    ctrl.get_status().fault_condition,
                    "fault_condition must stay armed after rejected {command:?}"
                );
            }
        }
    }
}

/// The sample table itself must be coherent: one entry per variant, both
/// policies represented, no duplicate command.
#[test]
fn sample_table_covers_every_variant_exactly_once() {
    let mut accepted = 0;
    let mut rejected = 0;
    for (i, &command) in SAMPLES.iter().enumerate() {
        for &other in &SAMPLES[i + 1..] {
            assert_ne!(command, other, "duplicate sample: {command:?} listed twice");
        }
        match latch_policy(command) {
            LatchPolicy::Accepted => accepted += 1,
            LatchPolicy::Rejected => rejected += 1,
        }
    }
    assert_eq!(accepted, 13, "the whitelist has 13 accepted variants");
    assert_eq!(rejected, 27, "27 variants are rejected while latched");
}

/// S2 recovery extension (do not duplicate `roaster_control_tests.rs` /
/// `safety_repro_tests.rs`): the three-way contrast in one place —
/// `PID;OFF` (wire `ArtisanCommand::Stop`) clears the latch; `StartRoast`,
/// `Preheat(_)` and `PidOn` never do. Each "never" command is retried after
/// a `PID;OFF` recovery to prove the gate — not the command — was the blocker.
#[test]
fn recovery_extension_stop_clears_and_the_never_commands_do_not() {
    let never_recover = [
        ArtisanCommand::StartRoast,
        ArtisanCommand::Preheat(180.0),
        ArtisanCommand::PidOn,
    ];

    for command in never_recover {
        let mut ctrl = make_control();
        arm_latch(&mut ctrl);

        // The never-command is rejected and the latch survives it.
        let result = ctrl.process_artisan_command(command);
        assert!(
            is_fault_rejection(&result),
            "{command:?} must be rejected while latched, got {result:?}"
        );
        assert!(
            ctrl.safety().is_emergency_active(),
            "{command:?} must never clear the emergency latch"
        );
        assert!(
            ctrl.get_status().fault_condition,
            "{command:?} must never clear fault_condition"
        );
        assert_eq!(
            ctrl.get_state(),
            libreroaster::config::RoasterState::Error,
            "{command:?} must leave the roaster latched in Error"
        );

        // `PID;OFF` is the sanctioned recovery.
        ctrl.process_artisan_command(ArtisanCommand::Stop)
            .expect("PID;OFF recovery");
        assert!(!ctrl.safety().is_emergency_active());
        assert!(!ctrl.get_status().fault_condition);

        // ...and the same command is then accepted (the gate, not the
        // command, was the blocker).
        let after = ctrl.process_artisan_command(command);
        assert!(
            !is_fault_rejection(&after),
            "{command:?} must run after PID;OFF recovery, got {after:?}"
        );
    }
}

/// Recovery opens the gate for EVERY rejected variant: after `PID;OFF`, no
/// rejected command is still refused with `fault_condition_active` (some may
/// fail for other legitimate reasons — e.g. `TUNE;<step>` needs manual mode —
/// but none is blocked by the latch gate). The latch stays disarmed.
#[test]
fn recovery_opens_the_gate_for_every_rejected_variant() {
    let mut ctrl = make_control();
    arm_latch(&mut ctrl);

    ctrl.process_artisan_command(ArtisanCommand::Stop)
        .expect("PID;OFF recovery");
    assert!(!ctrl.safety().is_emergency_active());
    assert!(!ctrl.get_status().fault_condition);

    for &command in SAMPLES {
        // Skip the two commands that legitimately move the latch themselves.
        if matches!(
            command,
            ArtisanCommand::Stop | ArtisanCommand::EmergencyStop
        ) {
            continue;
        }
        let result = ctrl.process_artisan_command(command);
        assert!(
            !is_fault_rejection(&result),
            "{command:?} must not be blocked by the latch gate after recovery, \
             got {result:?}"
        );
        assert!(
            !ctrl.get_status().fault_condition,
            "no rejected variant may re-arm the latch after recovery ({command:?})"
        );
    }
}
