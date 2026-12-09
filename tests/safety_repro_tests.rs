//!
//! Each test documents a candidate finding. Tests that document current
//! (possibly undesirable) behaviour PASS and serve as evidence for the report.

#![cfg(all(test, feature = "test", not(target_arch = "riscv32")))]
#![allow(clippy::expect_used, clippy::unwrap_used)]

extern crate alloc;
extern crate std;

use std::boxed::Box;
use std::cell::RefCell;

use embassy_time::{Duration, Instant};

use libreroaster::common::{StubFan, StubHeater};
use libreroaster::config::constants::{
    RoasterState, FAN_MIN_SAFETY_PCT, MAX_ROAST_TIME_SECS, OVERTEMP_THRESHOLD,
    PID_CYCLE_TIME_MAX_MS, PID_CYCLE_TIME_MIN_MS,
};
use libreroaster::config::{ArtisanCommand, SystemStatus};
use libreroaster::control::controllers::ActuatorController;
use libreroaster::control::roaster_control::RoasterControl;
use libreroaster::control::traits::Fan;
use libreroaster::control::RoasterError;
use libreroaster::hardware::sensors::SensorConversionHub;

/// Build a stub `RoasterControl` for the safety repro tests.
fn make_control() -> RoasterControl {
    RoasterControl::new(
        Box::new(StubHeater::new()),
        Box::new(StubFan::new()),
        SensorConversionHub::new(),
    )
    .expect("test control should build")
}

/// Build a stub `RoasterControl` using the supplied fan implementation.
fn make_control_with_fan(fan: Box<dyn Fan + Send>) -> RoasterControl {
    RoasterControl::new(Box::new(StubHeater::new()), fan, SensorConversionHub::new())
        .expect("test control should build")
}

/// One control tick with fresh sensor data at the same instant.
fn tick(ctrl: &mut RoasterControl, bt: f32, et: f32, now: Instant) {
    ctrl.update_temperatures(bt, et, now).expect("temps");
    let _ = ctrl.update_control(now);
}

/// Fan whose emergency 100% path ALWAYS fails (every retry).
struct DeadFan {
    speed: RefCell<f32>,
}

impl DeadFan {
    fn new() -> Self {
        Self {
            speed: RefCell::new(0.0),
        }
    }
}

impl Fan for DeadFan {
    fn set_speed(&mut self, duty: f32) -> Result<(), RoasterError> {
        *self.speed.borrow_mut() = duty;
        Ok(())
    }
    fn emergency_set_speed(&mut self, _percentage: f32) -> Result<(), RoasterError> {
        Err(RoasterError::HardwareError {
            source: Some("dead_fan"),
        })
    }
    fn get_speed(&self) -> f32 {
        *self.speed.borrow()
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// Manual mode with a dead probe has NO
// sensor-based supervision
// ═══════════════════════════════════════════════════════════════════════════
//
// A shorted thermocouple reads ~0 °C without setting the MAX31856 fault bit,
// and `is_temperature_valid` accepts it (sensor.rs:278-280), so:
//   - overtemp trap: never fires (0 °C < 260 °C)
//   - NaN trap:      never fires (0.0 is finite)
//   - RoR guard:     not armed in manual mode (pid_enabled == false)
//   - probe-stuck:   armed at any duty > 0; two-stage in manual
//                    300 s. The loop spans 118.8 s of synthetic control time
//                    (360 × 330 ms), so neither stage elapses inside it.
//   - staleness:     reads keep arriving, so never stale
//   - comms-idle:    Artisan polls READ every ~1 s, refreshing
//                    `last_command_received_at_ms` on EVERY command
//                    (roaster_control.rs:1079) — the 15 s idle backstop
//                    never elapses in a live session
// The only backstop left for the blind loop is MAX_ROAST_TIME (30 min).
#[test]
fn s1_dead_probe_manual_roast_runs_without_sensor_supervision() {
    let mut ctrl = make_control();
    let t0 = Instant::now();
    tick(&mut ctrl, 25.0, 30.0, t0);

    // Commands ride the SAME synthetic clock as the control ticks: the plain
    // `process_artisan_command` stamps the command with the real wall clock,
    // which would desync `last_command_received_at_ms` from the synthetic tick
    // time and trip the 15 s comms-idle backstop mid-loop.
    ctrl.process_artisan_command_at(ArtisanCommand::SetHeater(30), t0)
        .expect("OT1 30");
    assert!(ctrl.get_status().artisan_control);

    // ~2 minutes of simulated roasting with the dead probe (valid 0.0 °C) and
    // Artisan-style READ polling on every tick. Each tick advances ONE embedded
    // control interval (330 ms) on a synthetic clock anchored at `t0`, so 360
    // ticks span 118.8 s of CONTROL time: long enough for the 50 %/s slew to
    // ramp clear of the SSR min-duty deadband — where `effective_percentage`
    // publishes exactly 0.0 and the real-clock version of this loop was a
    // wall-clock coin flip (see S2's note) — and short enough to stay under the
    // manual probe-stuck latch (300 s).
    let mut last = t0;
    for i in 0..360 {
        let now = t0 + Duration::from_millis(330 * (i + 1));
        last = now;
        ctrl.update_temperatures(0.0, 0.0, now)
            .expect("dead probe read");
        ctrl.process_artisan_command_at(ArtisanCommand::ReadStatus, now)
            .expect("READ poll");
        let _ = ctrl.update_control(now);
    }

    // No trap fired: the heater kept running blind.
    assert!(
        !ctrl.safety().is_emergency_active(),
        "S1: no supervision fires during a dead-probe manual roast at 30%"
    );
    assert_eq!(ctrl.get_state(), RoasterState::Idle);
    assert!(
        ctrl.get_status().ssr_output > 0.0,
        "S1: the heater keeps running blind"
    );
    assert_eq!(
        ctrl.get_status().fan_output,
        FAN_MIN_SAFETY_PCT,
        "the fan interlock floor is the only protection still active"
    );

    // The LAST resort is temporal: MAX_ROAST_TIME (30 min) eventually fires.
    // `far` derives from the SYNTHETIC last tick (never the real wall clock),
    // keeping the whole backstop check on the deterministic clock.
    let far = last + Duration::from_millis((MAX_ROAST_TIME_SECS as u64 + 60) * 1000);
    ctrl.update_temperatures(0.0, 0.0, far).expect("read");
    ctrl.process_artisan_command_at(ArtisanCommand::ReadStatus, far)
        .expect("READ poll");
    let _ = ctrl.update_control(far);
    assert!(
        ctrl.safety().is_emergency_active(),
        "S1: only the 30-minute temporal backstop eventually fires"
    );
}

// ═══════════════════════════════════════════════════════════════════════════
// S2 — a serial START/PREHEAT must NOT clear a latched emergency
// ═══════════════════════════════════════════════════════════════════════════
//
// `PID;OFF` (`ArtisanCommand::Stop`) is the only recovery. Before the fix,
// START/PREHEAT were whitelisted during `fault_condition` and called
// `clear_emergency_explicit`, so any serial client able to emit START + OT1
// defeated the latch without diagnosing the cause.
#[test]
fn s2_start_and_preheat_cannot_clear_a_latched_emergency() {
    let mut ctrl = make_control();
    let t0 = Instant::now();

    // Arm a real latched emergency via the overtemp trap.
    let _ = ctrl.update_temperatures(OVERTEMP_THRESHOLD + 10.0, 25.0, t0);
    assert!(ctrl.safety().is_emergency_active());
    assert_eq!(ctrl.get_state(), RoasterState::Error);
    assert!(ctrl.get_status().fault_condition);

    // Positive control: a NON-whitelisted heater command is rejected while
    // the fault is latched. All commands below run on the synthetic command
    // clock (`t0`, CORE-0) so the re-energization assertion cannot depend on
    // wall-clock scheduling (see the note at the end of the test).
    let rejected = ctrl.process_artisan_command_at(ArtisanCommand::SetHeater(100), t0);
    assert!(
        rejected.is_err(),
        "OT1 must be rejected while fault_condition is active"
    );

    // START and PREHEAT are no longer recovery paths: both are rejected and
    // the latch stays armed.
    for command in [ArtisanCommand::StartRoast, ArtisanCommand::Preheat(180.0)] {
        let result = ctrl.process_artisan_command_at(command, t0);
        assert!(
            matches!(
                result,
                Err(RoasterError::InvalidState {
                    source: Some("fault_condition_active")
                })
            ),
            "{command:?} must be rejected while latched, got {result:?}"
        );
        assert!(
            ctrl.safety().is_emergency_active(),
            "{command:?} must not clear the emergency latch"
        );
        assert!(
            ctrl.get_status().fault_condition,
            "{command:?} must not clear fault_condition"
        );
        assert_eq!(ctrl.get_state(), RoasterState::Error);
    }

    // `PID;OFF` is the sanctioned recovery and the only way back to Idle.
    ctrl.process_artisan_command_at(ArtisanCommand::Stop, t0)
        .expect("PID;OFF must recover");
    assert!(!ctrl.safety().is_emergency_active());
    assert!(!ctrl.get_status().fault_condition);
    assert_eq!(ctrl.get_state(), RoasterState::Idle);

    // Only now can the heater be re-energized. The control tick lands one
    // full embedded interval (~330 ms) later on the same synthetic clock:
    // the 50 %/s slew then ramps to ≈16.5 %, far above the SSR min-duty snap
    // (`SSR_MIN_DUTY_TICKS`), so `ssr_output > 0` is deterministic. With the
    // real clock this assertion was a wall-clock coin flip — the µs-scale gap
    // between the recovery and the tick left the ramp inside the min-duty
    // deadband (where `effective_percentage` publishes exactly 0.0) and the
    // SSR cycle guard still busy, flipping the test with scheduler noise.
    ctrl.process_artisan_command_at(ArtisanCommand::SetHeater(100), t0)
        .expect("re-energization accepted after PID;OFF");
    let t1 = t0 + Duration::from_millis(330);
    tick(&mut ctrl, 150.0, 25.0, t1);
    assert!(
        ctrl.get_status().ssr_output > 0.0,
        "S2: heater re-energized after explicit PID;OFF recovery"
    );
}

// ═══════════════════════════════════════════════════════════════════════════
// S9 — the control layer clamps `PID;CT` even when the parser is bypassed
// ═══════════════════════════════════════════════════════════════════════════
//
// The parser bounds `PID;CT` to `PID_CYCLE_TIME_MIN_MS..=PID_CYCLE_TIME_MAX_MS`,
// but a direct `ArtisanCommand::SetPidCycleTime` call used to store any u32.
// With `u32::MAX`, `update_pid_control`'s throttle never expires and
// regulation freezes on the last output. The handler now clamps.
#[test]
fn s3_pid_cycle_time_huge_is_clamped_by_the_control_layer() {
    let mut ctrl = make_control();

    ctrl.process_artisan_command(ArtisanCommand::SetPidCycleTime(u32::MAX))
        .expect("PID;CT max is accepted but clamped");
    assert_eq!(
        ctrl.get_status().pid_cycle_time_ms,
        PID_CYCLE_TIME_MAX_MS,
        "S9: u32::MAX must be clamped to the documented maximum"
    );

    ctrl.process_artisan_command(ArtisanCommand::SetPidCycleTime(0))
        .expect("PID;CT zero is accepted but clamped");
    assert_eq!(
        ctrl.get_status().pid_cycle_time_ms,
        PID_CYCLE_TIME_MIN_MS,
        "S9: 0 ms must be clamped to the documented minimum"
    );
}

#[test]
fn s3_bounded_cycle_time_resumes_regulation_after_the_max_interval() {
    let mut ctrl = make_control();
    let t0 = Instant::now();
    tick(&mut ctrl, 25.0, 30.0, t0);
    ctrl.process_artisan_command(ArtisanCommand::SetPidGain(1.0, 0.05, 0.0))
        .expect("PIDGAIN");
    ctrl.process_artisan_command(ArtisanCommand::SetPidCycleTime(u32::MAX))
        .expect("PID;CT max (clamped)");
    ctrl.process_artisan_command(ArtisanCommand::Preheat(50.0))
        .expect("preheat");

    let t1 = t0 + Duration::from_millis(330);
    tick(&mut ctrl, 25.0, 30.0, t1);
    let first_output = ctrl.get_status().ssr_output;
    assert!(
        first_output > 0.0 && first_output < 100.0,
        "first PID cycle lands mid-range (kp=1, error 25 °C)"
    );

    // The bounded maximum still throttles, so the next few ticks hold the
    // output. After the max interval the PID must compute again instead of
    // staying frozen forever.
    for i in 0..40 {
        let t = t0 + Duration::from_millis(330 * (i + 2));
        tick(&mut ctrl, 25.0, 30.0, t);
    }
    assert_eq!(ctrl.get_status().ssr_output, first_output);

    let t2 = t0 + Duration::from_millis(u64::from(PID_CYCLE_TIME_MAX_MS) + 1_000);
    // Refresh the command clock so the comms-idle backstop (15 s with the
    // heater on) cannot mask the PID throttle under test.
    ctrl.status_mut().last_command_received_at_ms = t2.as_millis();
    tick(&mut ctrl, 25.0, 30.0, t2);
    assert_ne!(
        ctrl.get_status().ssr_output,
        first_output,
        "S9: after the bounded max interval the PID must recompute"
    );
}

// ═══════════════════════════════════════════════════════════════════════════
// Internal-trap emergencies must propagate a total fan failure
// ═══════════════════════════════════════════════════════════════════════════
//
// A trap with an unresponsive fan escalates as
// `Err(HardwareError { source: "emergency_fan_failed" })` so the control loop
// surfaces an ERR to Artisan ("no fan means unsafe to continue").
#[test]
fn s4_internal_trap_absorbs_fan_failure() {
    let mut ctrl = make_control_with_fan(Box::new(DeadFan::new()));
    let now = Instant::now();

    let result = ctrl.update_temperatures(OVERTEMP_THRESHOLD + 10.0, 25.0, now);
    assert!(
        matches!(
            result,
            Err(RoasterError::HardwareError {
                source: Some("emergency_fan_failed")
            })
        ),
        "S4 fix: a total fan failure during an internal trap must escalate as \
         HardwareError(emergency_fan_failed), got {result:?}"
    );
    assert_eq!(ctrl.get_state(), RoasterState::Error);
    assert!(ctrl.safety().is_emergency_active());
    assert_eq!(ctrl.get_status().ssr_output, 0.0, "heater off");

    // The fan retries exhausted and never moved — and now the error channel
    // surfaced it: the trap is no longer indistinguishable from a fan-OK
    // overtemp.
    assert_ne!(
        ctrl.get_status().fan_output,
        100.0,
        "fan never reached 100 % (retries exhausted)"
    );
}

// ═══════════════════════════════════════════════════════════════════════════
// NaN into the actuator is rejected instead of poisoning ssr_output
// and disarming the temporal backstops
// ═══════════════════════════════════════════════════════════════════════════
//
// Non-finite `desired` is rejected with
// `Err(InvalidState(non_finite_heater_output))` before any state mutation —
// the control loop escalates it to a latched emergency (fail-safe).
#[test]
fn s5_nan_input_poisons_ssr_output_and_disarms_backstops() {
    let mut status = SystemStatus::default();
    let mut act = ActuatorController::new(Box::new(StubHeater::new()), Box::new(StubFan::new()));
    let now = Instant::from_millis(1_000);

    let result = act.apply_guarded_heater(f32::NAN, now, false, &mut status);

    assert!(
        matches!(
            result,
            Err(RoasterError::InvalidState {
                source: Some("non_finite_heater_output")
            })
        ),
        "S5 fix: NaN must be rejected before any state mutation, got {result:?}"
    );
    assert!(
        !status.ssr_output.is_nan(),
        "S5: ssr_output must stay finite — NaN here makes comms-idle and \
         MAX_ROAST_TIME inert (NaN > 0.0 == false)"
    );
    assert!(
        status.ssr_output <= 0.0,
        "S5: with a rejected NaN the output stays at the previous value"
    );

    // Same for +Inf/-Inf — every non-finite class must be rejected.
    for hostile in [f32::INFINITY, f32::NEG_INFINITY] {
        let result = act.apply_guarded_heater(hostile, now, false, &mut status);
        assert!(
            result.is_err(),
            "S5: {hostile:?} must be rejected too, got {result:?}"
        );
        assert!(status.ssr_output.is_finite());
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// OT2 below the fan floor is clamped on the command path too
// ═══════════════════════════════════════════════════════════════════════════
//
// The command path applies the same interlock whenever the heater is energized,
// so the fan never dips below the floor even for one command.
#[test]
fn s6_ot2_zero_bypasses_fan_floor_until_next_tick() {
    let mut ctrl = make_control();
    // consecutive `Instant::now()` calls can return the SAME tick, which
    // zeroes the slew limiter's dt (`actual_output = slewing + 50·dt = 0`)
    // and leaves `ssr_output == 0.0` — the clamp gate below would then see
    // "heater off" and skip the fan floor, making this test flaky depending
    // on scheduler timing. Advance the clock explicitly so every tick and
    // command sees dt > 0.
    let t0 = Instant::now();
    tick(&mut ctrl, 25.0, 30.0, t0);

    ctrl.process_artisan_command(ArtisanCommand::SetHeater(50))
        .expect("OT1 50");
    // +500 ms: slew applies (dt > 0) and the SSR cycle guard (100 ms) is
    // open again, so this tick physically applies the heater.
    let t1 = t0 + Duration::from_millis(500);
    tick(&mut ctrl, 25.0, 30.0, t1);
    assert_eq!(
        ctrl.get_status().fan_output,
        FAN_MIN_SAFETY_PCT,
        "floor applied on the tick"
    );

    // OT2 0 while the heater is ON: the command path now clamps to the floor
    // immediately — no 0 % airflow window.
    ctrl.process_artisan_command(ArtisanCommand::SetFanSpeed(0, false))
        .expect("OT2 0");
    assert_eq!(
        ctrl.get_status().fan_output,
        FAN_MIN_SAFETY_PCT,
        "S6 fix: OT2 0 with heater on must clamp to FAN_MIN_SAFETY_PCT on the \
         command path (no 0 % window)"
    );
    assert!(
        ctrl.get_status().ssr_output > 0.0,
        "the heater stays on during the fan-zero window"
    );

    // The floor also re-asserts on the next control tick (idempotent).
    let t2 = t1 + Duration::from_millis(500);
    tick(&mut ctrl, 25.0, 30.0, t2);
    assert_eq!(
        ctrl.get_status().fan_output,
        FAN_MIN_SAFETY_PCT,
        "floor restored on the next tick"
    );
}
