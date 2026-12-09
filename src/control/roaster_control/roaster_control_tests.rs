#![allow(clippy::unwrap_used)]
use super::*;
use crate::common::{StubFan, StubHeater};
use crate::config::{ArtisanCommand, RoasterCommand, RoasterState, SsrHardwareStatus};
use crate::control::traits::{Fan, Heater};
use crate::hardware::sensors::SensorConversionHub;
use alloc::boxed::Box;
use alloc::sync::Arc;
use core::cell::RefCell;
use critical_section::Mutex;
use embassy_time::Instant;

fn make_control() -> RoasterControl {
    let heater = Box::new(StubHeater::new());
    let fan = Box::new(StubFan::new());
    RoasterControl::new(heater, fan, SensorConversionHub::new()).expect("test control should build")
}

fn make_control_with_stubs(heater: StubHeater, fan: StubFan) -> RoasterControl {
    RoasterControl::new(Box::new(heater), Box::new(fan), SensorConversionHub::new())
        .expect("test control should build")
}

// ── Construction and static methods ──────────

#[test]
fn construction_defaults_to_idle() {
    let ctrl = make_control();
    assert_eq!(ctrl.get_state(), RoasterState::Idle);
    assert_eq!(ctrl.get_status().state, RoasterState::Idle);
    assert!(!ctrl.get_status().fault_condition);
    assert_eq!(ctrl.get_fan_speed(), 0.0);
}

#[test]
fn is_temperature_valid_accepts_normal() {
    assert!(RoasterControl::is_temperature_valid(25.0));
    assert!(RoasterControl::is_temperature_valid(0.0));
    assert!(RoasterControl::is_temperature_valid(200.0));
}

#[test]
fn is_temperature_valid_rejects_nan() {
    assert!(!RoasterControl::is_temperature_valid(f32::NAN));
}

#[test]
fn is_temperature_valid_rejects_extreme() {
    assert!(!RoasterControl::is_temperature_valid(9999.0));
    assert!(!RoasterControl::is_temperature_valid(-9999.0));
}

// ── Getters ─────────────────────────────────

#[test]
fn get_fan_speed_returns_status_value() {
    let ctrl = make_control();
    assert_eq!(ctrl.get_fan_speed(), 0.0);
}

#[test]
fn status_mut_allows_modification() {
    let mut ctrl = make_control();
    let status = ctrl.status_mut();
    status.bean_temp = 150.0;
    status.env_temp = 200.0;
    assert_eq!(ctrl.get_status().bean_temp, 150.0);
    assert_eq!(ctrl.get_status().env_temp, 200.0);
}

// ── Emergency shutdown ──────────────────────

#[test]
fn emergency_shutdown_changes_state_and_returns_error() {
    let mut ctrl = make_control();
    let result = ctrl.emergency_shutdown("test shutdown");
    assert!(matches!(
        result,
        Err(RoasterError::EmergencyShutdown { .. })
    ));
    assert_eq!(ctrl.get_state(), RoasterState::Error);
    assert!(ctrl.get_status().fault_condition);
}

#[test]
fn emergency_shutdown_fan_goes_to_100() {
    let heater = StubHeater::new();
    let fan = StubFan::new();
    let mut ctrl = make_control_with_stubs(heater, fan);
    let _ = ctrl.emergency_shutdown("test");
    assert_eq!(ctrl.get_status().fan_output, 100.0);
}

// ── Overtemp regression ─────────────────────

#[test]
fn mark_overtemp_regression_active_sets_flag() {
    let mut ctrl = make_control();
    ctrl.mark_overtemp_regression_active(true);
    assert!(ctrl.get_status().overtemp_regression_active);
}

#[test]
fn mark_overtemp_regression_active_clears_flag() {
    let mut ctrl = make_control();
    ctrl.mark_overtemp_regression_active(true);
    ctrl.mark_overtemp_regression_active(false);
    assert!(!ctrl.get_status().overtemp_regression_active);
}

// ── Update temperatures ─────────────────────

#[test]
fn update_temperatures_normal() {
    let mut ctrl = make_control();
    let now = Instant::from_millis(1000);
    let result = ctrl.update_temperatures(150.0, 120.0, now);
    assert!(result.is_ok());
    assert_eq!(ctrl.get_status().bean_temp, 150.0);
    assert_eq!(ctrl.get_status().env_temp, 120.0);
}

#[test]
fn update_temperatures_overtemp_triggers_emergency() {
    let mut ctrl = make_control();
    let now = Instant::from_millis(1000);
    // OVERTEMP_THRESHOLD is 260°C, MAX_VALID_TEMP is 350°C
    let result = ctrl.update_temperatures(300.0, 25.0, now);
    assert!(result.is_err());
    assert_eq!(ctrl.get_state(), RoasterState::Error);
    assert!(ctrl.get_status().fault_condition);
}

// ── Process command ─────────────────────────

#[test]
fn process_stop_roast_returns_to_idle() {
    let mut ctrl = make_control();
    let now = Instant::from_millis(1000);
    let result = ctrl.process_command(RoasterCommand::StopRoast, now);
    assert!(result.is_ok());
    assert_eq!(ctrl.get_state(), RoasterState::Idle);
}

#[test]
fn process_stop_roast_clears_fault() {
    let heater = StubHeater::new();
    let fan = StubFan::new();
    let mut ctrl = make_control_with_stubs(heater, fan);
    let _ = ctrl.emergency_shutdown("fault");
    assert!(ctrl.get_status().fault_condition);
    let now = Instant::from_millis(2000);
    let result = ctrl.process_command(RoasterCommand::StopRoast, now);
    assert!(result.is_ok());
    assert!(!ctrl.get_status().fault_condition);
}

#[test]
fn process_emergency_stop_triggers_safety() {
    let heater = StubHeater::new();
    let fan = StubFan::new();
    let mut ctrl = make_control_with_stubs(heater, fan);
    let now = Instant::from_millis(1000);
    let result = ctrl.process_command(RoasterCommand::EmergencyStop, now);
    assert!(matches!(
        result,
        Err(RoasterError::TemperatureOutOfRange { .. })
    ));
    assert!(ctrl.get_status().fault_condition);
}

#[test]
fn process_set_heater_manual_triggers_manual_policy() {
    let heater = StubHeater::new();
    let fan = StubFan::new();
    let mut ctrl = make_control_with_stubs(heater, fan);
    let now = Instant::from_millis(1000);
    let result = ctrl.process_command(RoasterCommand::SetHeaterManual(50), now);
    assert!(result.is_ok());
}

#[test]
fn process_set_fan_manual_triggers_manual_policy() {
    let heater = StubHeater::new();
    let fan = StubFan::new();
    let mut ctrl = make_control_with_stubs(heater, fan);
    let now = Instant::from_millis(1000);
    let result = ctrl.process_command(RoasterCommand::SetFanManual(75), now);
    assert!(result.is_ok());
}

// ── Process Artisan command ─────────────────

#[test]
fn artisan_stop_returns_ok() {
    let mut ctrl = make_control();
    let result = ctrl.process_artisan_command(ArtisanCommand::Stop);
    assert!(result.is_ok());
}

#[test]
fn artisan_emergency_stop_triggers_emergency() {
    // The name promises the emergency *latch*, so pin it: Error state,
    // fault_condition, and the safety-latch flag must all be set after
    // `EmergencyStop` (mirrors stop_latches_then_off_recovers below).
    let mut ctrl = make_control();
    let result = ctrl.process_artisan_command(ArtisanCommand::EmergencyStop);
    assert!(result.is_ok());
    assert_eq!(ctrl.get_state(), RoasterState::Error);
    assert!(ctrl.get_status().fault_condition);
    assert!(
        ctrl.safety().is_emergency_active(),
        "EmergencyStop must arm the safety latch"
    );
}

#[test]
fn artisan_set_pid_gain_updates_gains() {
    let mut ctrl = make_control();
    let result = ctrl.process_artisan_command(ArtisanCommand::SetPidGain(1.0, 0.1, 0.05));
    assert!(result.is_ok());
}

#[test]
fn artisan_set_target_temp_valid() {
    let mut ctrl = make_control();
    let result = ctrl.process_artisan_command(ArtisanCommand::SetTargetTemp(200.0));
    assert!(result.is_ok());
    assert_eq!(ctrl.get_status().target_temp, 200.0);
}

#[test]
fn artisan_set_target_temp_out_of_range_rejected() {
    let mut ctrl = make_control();
    let result = ctrl.process_artisan_command(ArtisanCommand::SetTargetTemp(999.0));
    assert!(matches!(
        result,
        Err(RoasterError::InvalidState {
            source: Some("target_temp_out_of_range")
        })
    ));
}

#[test]
fn artisan_start_roast_starts_streaming() {
    let mut ctrl = make_control();
    let result = ctrl.process_artisan_command(ArtisanCommand::StartRoast);
    assert!(result.is_ok());
}

#[test]
fn artisan_set_pid_channel_switches_channel() {
    let mut ctrl = make_control();
    let result = ctrl.process_artisan_command(ArtisanCommand::SetPidChannel(1));
    assert!(result.is_ok());
    assert_eq!(ctrl.get_status().pid_channel, 1);
}

#[test]
fn artisan_set_pid_cycle_time_updates() {
    let mut ctrl = make_control();
    let result = ctrl.process_artisan_command(ArtisanCommand::SetPidCycleTime(500));
    assert!(result.is_ok());
    assert_eq!(ctrl.get_status().pid_cycle_time_ms, 500);
}

#[test]
fn artisan_set_pid_output_limits_updates() {
    let mut ctrl = make_control();
    let result = ctrl.process_artisan_command(ArtisanCommand::SetPidOutputLimits(10.0, 90.0));
    assert!(result.is_ok());
    assert_eq!(ctrl.get_status().pid_output_min, 10.0);
    assert_eq!(ctrl.get_status().pid_output_max, 90.0);
}

#[test]
fn artisan_chan_returns_ok() {
    let mut ctrl = make_control();
    let result = ctrl.process_artisan_command(ArtisanCommand::Chan(4));
    assert!(result.is_ok());
}

#[test]
fn t8_chan_accepts_supported_mappings() {
    let mut ctrl = make_control();
    // ET=1/BT=2 (Artisan's default), ET=1/BT=2 with CH3/CH4 digits,
    // CHAN;0200 (ET none, BT=2) and CHAN;0000 (both none).
    for code in [1200u16, 1234, 200, 0] {
        assert!(
            ctrl.process_artisan_command(ArtisanCommand::Chan(code))
                .is_ok(),
            "CHAN;{code:04} must be accepted"
        );
    }
}

#[test]
fn t8_chan_rejects_unsupported_mappings() {
    let mut ctrl = make_control();
    // ET=2/BT=1 (swapped curves) and ET=3 (channel we do not wire).
    for code in [2100u16, 3400] {
        let result = ctrl.process_artisan_command(ArtisanCommand::Chan(code));
        assert!(result.is_err(), "CHAN;{code:04} must be rejected (T8)");
    }
}

#[test]
fn artisan_units_returns_ok() {
    let mut ctrl = make_control();
    let result = ctrl.process_artisan_command(ArtisanCommand::Units(true));
    assert!(result.is_ok());
}

#[test]
fn artisan_filt_returns_ok() {
    let mut ctrl = make_control();
    let result = ctrl.process_artisan_command(ArtisanCommand::Filt(5));
    assert!(result.is_ok());
}

#[test]
fn artisan_status_report_returns_ok() {
    let mut ctrl = make_control();
    let result = ctrl.process_artisan_command(ArtisanCommand::StatusReport);
    assert!(result.is_ok());
}

#[test]
fn artisan_preheat_sets_target() {
    let mut ctrl = make_control();
    let result = ctrl.process_artisan_command(ArtisanCommand::Preheat(180.0));
    assert!(result.is_ok());
}

#[test]
fn artisan_set_profile_with_no_data_returns_ok() {
    let mut ctrl = make_control();
    let result = ctrl.process_artisan_command(ArtisanCommand::SetProfile);
    assert!(result.is_ok());
}

#[test]
fn artisan_set_fan_profile_with_no_data_returns_ok() {
    let mut ctrl = make_control();
    let result = ctrl.process_artisan_command(ArtisanCommand::SetFanProfile);
    assert!(result.is_ok());
}

// ── BUG-2c-1 (audit 2026-10-04): a refused PROFILE/FANPROFILE must not
// leave an orphaned staged payload behind ──────────
//
// Lib tests run in parallel threads over the SAME global parser FIFOs, and
// the parser's own tests stage `0,180;120,200` / `0,20;60,50;120,100` /
// `0,30` without consuming them — so these tests match leaked payloads by
// UNIQUE marker content, never by FIFO position or emptiness.

fn take_profiles_while_matching(marker_temp: f32) -> bool {
    let mut leaked = false;
    while let Some(profile) = crate::input::parser::take_profile() {
        if profile
            .setpoints
            .iter()
            .any(|sp| sp.temperature == marker_temp)
        {
            leaked = true;
        }
    }
    leaked
}

fn take_fan_profiles_while_matching(marker_speed: u8) -> bool {
    let mut leaked = false;
    while let Some(profile) = crate::input::parser::fan_profile_take() {
        if profile
            .setpoints
            .iter()
            .any(|sp| sp.fan_speed == marker_speed)
        {
            leaked = true;
        }
    }
    leaked
}

#[test]
fn set_profile_rejected_under_latch_drains_staged_profile_fifo() {
    let mut ctrl = make_control();
    let _ = ctrl.emergency_shutdown("test latch");

    // Parse-time staging is the production path: the payload lands in the
    // parser FIFO when the PROFILE line is parsed, before dispatch.
    assert!(matches!(
        crate::input::parse_artisan_command("PROFILE;7,77;42,133"),
        Ok(ArtisanCommand::SetProfile)
    ));

    // The latch gate refuses the command...
    assert!(ctrl
        .process_artisan_command(ArtisanCommand::SetProfile)
        .is_err());

    // ...and the staged payload (marker 77) must be GONE, not left for the
    // next roast to silently apply.
    assert!(
        !take_profiles_while_matching(77.0),
        "a refused PROFILE must not leave an orphaned staged payload"
    );
}

#[test]
fn set_fan_profile_rejected_under_latch_drains_staged_fifo() {
    let mut ctrl = make_control();
    let _ = ctrl.emergency_shutdown("test latch");

    assert!(matches!(
        crate::input::parse_artisan_command("FANPROFILE;11,77;22,33"),
        Ok(ArtisanCommand::SetFanProfile)
    ));

    assert!(ctrl
        .process_artisan_command(ArtisanCommand::SetFanProfile)
        .is_err());

    assert!(
        !take_fan_profiles_while_matching(77),
        "a refused FANPROFILE must not leave an orphaned staged payload"
    );
}

#[test]
fn profile_echo_across_latch_recovery_is_eliminated() {
    // End-to-end shape of BUG-2c-1: the operator loads a profile while the
    // device is latched (refused + drained), recovers, then loads the real
    // profile — the applied roast curve must never be the refused one.
    let mut ctrl = make_control();
    let _ = ctrl.emergency_shutdown("test latch");

    assert!(matches!(
        crate::input::parse_artisan_command("PROFILE;7,77;42,133"),
        Ok(ArtisanCommand::SetProfile)
    ));
    assert!(ctrl
        .process_artisan_command(ArtisanCommand::SetProfile)
        .is_err());

    // Sanctioned recovery: `PID;OFF` parses to `ArtisanCommand::Stop` and
    // clears the latch.
    assert!(ctrl.process_artisan_command(ArtisanCommand::Stop).is_ok());
    assert!(!ctrl.get_status().fault_condition);

    // The new batch's profile stages and dispatches cleanly.
    assert!(matches!(
        crate::input::parse_artisan_command("PROFILE;13,123;99,210"),
        Ok(ArtisanCommand::SetProfile)
    ));
    assert!(ctrl
        .process_artisan_command(ArtisanCommand::SetProfile)
        .is_ok());

    // The applied curve must NOT contain the refused profile's marker
    // (77); with the drain fix, only the fresh profile got applied.
    let applied = ctrl
        .active_profile
        .as_ref()
        .expect("a profile must be applied after dispatch");
    assert!(
        !applied.setpoints.iter().any(|sp| sp.temperature == 77.0),
        "the refused profile must never be the one applied (got {:?})",
        applied.setpoints
    );
}

#[test]
fn artisan_run_regression_returns_ok() {
    let mut ctrl = make_control();
    let result = ctrl.process_artisan_command(ArtisanCommand::RunRegression);
    assert!(result.is_ok());
}

#[test]
fn accessor_methods_return_references() {
    // Prove the accessors return LIVE references: mutate through the `_mut`
    // pair and verify the change is visible through the read accessor.
    let mut ctrl = make_control();

    // safety: activate via safety_mut, observe via safety.
    assert!(!ctrl.safety().is_emergency_active(), "starts clean");
    ctrl.safety_mut().activate_emergency();
    assert!(
        ctrl.safety().is_emergency_active(),
        "safety_mut() mutation must be visible through safety()"
    );
    ctrl.safety_mut().clear_emergency();
    assert!(!ctrl.safety().is_emergency_active(), "cleared");

    // sensor: a temperature update must be visible through sensor().
    let now = Instant::from_millis(1000);
    ctrl.update_temperatures(150.0, 120.0, now).expect("temps");
    assert_eq!(
        ctrl.sensor().last_temp_read(),
        Some(now),
        "sensor() must return the live sensor controller state"
    );

    // actuator: the default StubHeater reports Available.
    assert_eq!(
        ctrl.actuator().get_ssr_hardware_status(),
        crate::config::constants::SsrHardwareStatus::Available,
        "actuator() must return the live actuator controller state"
    );

    // dispatch: default state is not streaming.
    assert!(
        !ctrl.dispatch().is_streaming(&ctrl.get_status()),
        "dispatch() must reflect the live dispatcher state"
    );
}

// ── Read status (READ command) ──────────────

#[test]
fn artisan_read_status_returns_ok() {
    let mut ctrl = make_control();
    let result = ctrl.process_artisan_command(ArtisanCommand::ReadStatus);
    assert!(result.is_ok());
}

// ── STOP bricks the roaster — OFF must recover ───────

#[test]
fn stop_latches_then_off_recovers() {
    // `STOP` (→ EmergencyStop) arms the latch and leaves the device bricked
    // (the sanctioned recovery, `RoasterCommand::StopRoast`, has no protocol
    // producer). `OFF` (which parses to `ArtisanCommand::Stop`, token
    // "OFF"/"PID,OFF") must un-latch and return the roaster to a
    // controllable state.
    let mut ctrl = make_control();

    // Arm the latch the way `STOP` does.
    let r = ctrl.process_artisan_command(ArtisanCommand::EmergencyStop);
    assert!(r.is_ok(), "STOP path must succeed at arming the latch");
    assert!(ctrl.safety().is_emergency_active());
    assert!(ctrl.get_status().fault_condition);
    assert_eq!(ctrl.get_state(), RoasterState::Error);

    // Any non-whitelisted command must still be rejected while latched.
    let blocked = ctrl.process_artisan_command(ArtisanCommand::SetHeater(50));
    assert!(blocked.is_err(), "Latch must reject heater commands");

    // `OFF` must clear the latch and recover.
    let recover = ctrl.process_artisan_command(ArtisanCommand::Stop);
    assert!(recover.is_ok(), "OFF recovery path must succeed");
    assert!(
        !ctrl.safety().is_emergency_active(),
        "OFF must clear the emergency latch"
    );
    assert!(
        !ctrl.get_status().fault_condition,
        "OFF must clear fault_condition"
    );
    assert_eq!(
        ctrl.get_state(),
        RoasterState::Idle,
        "OFF recovery returns the roaster to Idle"
    );

    // After recovery a heater command must work again — i.e. the device
    // is no longer bricked.
    let after = ctrl.process_artisan_command(ArtisanCommand::SetHeater(50));
    assert!(
        after.is_ok(),
        "Post-recovery heater command must be accepted: {:?}",
        after
    );
}

#[test]
fn stop_streaming_does_not_clear_state_while_latched() {
    // While the emergency latch is armed, `stop_streaming` must NOT repaint
    // the state to `Idle`. The `EmergencyStop` handler reaches
    // `dispatch.stop_streaming` without clearing the latch; the device must
    // remain visibly `Error` so telemetry does not claim "Idle" with the fan
    // pinned and commands rejected.
    let mut ctrl = make_control();
    let _ = ctrl.emergency_shutdown("test latch");
    assert_eq!(ctrl.get_state(), RoasterState::Error);

    // Driving the plain `EmergencyStop` artisan command again calls
    // `handle_emergency_stop`, which re-arms and re-stops without ever
    // clearing the latch — the state must stay `Error`.
    let r = ctrl.process_artisan_command(ArtisanCommand::EmergencyStop);
    assert!(r.is_ok());
    assert!(ctrl.safety().is_emergency_active());
    assert_eq!(
        ctrl.get_state(),
        RoasterState::Error,
        "Latched stop must keep state = Error, not Idle"
    );
    assert_eq!(ctrl.get_status().state, RoasterState::Error);
}

#[test]
fn off_rearms_ssr_hardware_status_without_fault() {
    let heater = StubHeater::new();
    heater.set_status(SsrHardwareStatus::NotDetected);
    let mut ctrl = make_control_with_stubs(heater, StubFan::new());
    assert_eq!(
        ctrl.get_status().ssr_hardware_status,
        SsrHardwareStatus::NotDetected
    );

    let r = ctrl.process_artisan_command(ArtisanCommand::Stop);
    assert!(r.is_ok(), "OFF must succeed: {:?}", r);
    assert_eq!(
        ctrl.get_status().ssr_hardware_status,
        SsrHardwareStatus::Available,
        "operator OFF must re-arm the SSR availability"
    );
}

#[test]
fn emergency_stop_does_not_rearm_ssr_hardware_status() {
    // The internal/emergency path must NOT re-arm: `EmergencyStop` is the
    // action that latches, not the one that recovers.
    let heater = StubHeater::new();
    heater.set_status(SsrHardwareStatus::Error);
    let mut ctrl = make_control_with_stubs(heater, StubFan::new());

    let r = ctrl.process_artisan_command(ArtisanCommand::EmergencyStop);
    assert!(r.is_ok());

    // The stub was moved into the control; verify via the published
    // status. `handle_emergency_stop` refreshes it from the driver
    // (`force_heater_off`), so it must still read the driver value
    // `NotDetected` — and crucially NOT `Available` (no re-arm).
    assert_eq!(
        ctrl.get_status().ssr_hardware_status,
        SsrHardwareStatus::NotDetected,
        "EmergencyStop must not re-arm the SSR availability"
    );
}

#[test]
fn off_with_latched_emergency_rearms_ssr_hardware_status() {
    // Latched path: OFF runs clear_emergency_explicit + handle_stop, both
    // of which re-arm (idempotent). The published status must recover.
    let heater = StubHeater::new();
    heater.set_status(SsrHardwareStatus::Error);
    let mut ctrl = make_control_with_stubs(heater, StubFan::new());

    let _ = ctrl.process_artisan_command(ArtisanCommand::EmergencyStop);
    assert!(ctrl.safety().is_emergency_active());

    let r = ctrl.process_artisan_command(ArtisanCommand::Stop);
    assert!(r.is_ok(), "OFF recovery must succeed: {:?}", r);
    assert_eq!(
        ctrl.get_status().ssr_hardware_status,
        SsrHardwareStatus::Available,
        "latched OFF recovery must re-arm the SSR availability"
    );
}

#[test]
fn start_with_latch_is_rejected_and_pid_off_rearms_ssr_hardware_status() {
    // S2: START no longer recovers a latch. `PID;OFF` does, and must re-arm
    // the SSR availability state machine.
    let heater = StubHeater::new();
    heater.set_status(SsrHardwareStatus::NotDetected);
    let mut ctrl = make_control_with_stubs(heater, StubFan::new());

    let _ = ctrl.process_artisan_command(ArtisanCommand::EmergencyStop);
    assert!(ctrl.safety().is_emergency_active());

    let r = ctrl.process_artisan_command(ArtisanCommand::StartRoast);
    assert!(r.is_err(), "START must be rejected while latched: {:?}", r);
    assert!(ctrl.safety().is_emergency_active());

    let r = ctrl.process_artisan_command(ArtisanCommand::Stop);
    assert!(r.is_ok(), "PID;OFF recovery must succeed: {:?}", r);
    assert_eq!(
        ctrl.get_status().ssr_hardware_status,
        SsrHardwareStatus::Available,
        "PID;OFF recovery must re-arm the SSR availability"
    );
}

// ── H11: PID;ON never clears a safety latch ──────────────

#[test]
fn pid_on_rejected_while_latched_and_keeps_latch() {
    // An automatic Artisan event (pidOnCHARGE sends PID;LIMIT + PID;ON)
    // must NOT re-energize the heater after a safety latch.
    let mut ctrl = make_control();
    let _ = ctrl.process_artisan_command(ArtisanCommand::EmergencyStop);
    assert!(ctrl.safety().is_emergency_active());

    let r = ctrl.process_artisan_command(ArtisanCommand::PidOn);
    assert!(
        r.is_err(),
        "PID;ON while latched must be rejected, got {:?}",
        r
    );
    assert!(
        ctrl.safety().is_emergency_active(),
        "latch must stay armed after PID;ON"
    );
    assert!(
        !ctrl.get_status().pid_enabled,
        "PID must not engage while latched"
    );
}

#[test]
fn pid_on_without_latch_enables_pid_like_start() {
    // Without a latch, PID;ON behaves like START (profile/default handoff)
    // but the distinction matters only for the latch path above.
    let mut ctrl = make_control();
    let r = ctrl.process_artisan_command(ArtisanCommand::PidOn);
    assert!(r.is_ok(), "PID;ON without latch must succeed: {:?}", r);
    assert!(ctrl.get_status().pid_enabled);
    assert_eq!(
        ctrl.get_state(),
        crate::config::constants::RoasterState::Heating
    );
}

#[test]
fn start_does_not_recover_latched_roaster() {
    // S2: START must not clear a safety latch; PID;OFF is the only recovery.
    let mut ctrl = make_control();
    let _ = ctrl.process_artisan_command(ArtisanCommand::EmergencyStop);
    assert!(ctrl.safety().is_emergency_active());

    let r = ctrl.process_artisan_command(ArtisanCommand::StartRoast);
    assert!(r.is_err(), "START must be rejected while latched: {:?}", r);
    assert!(ctrl.safety().is_emergency_active());

    ctrl.process_artisan_command(ArtisanCommand::Stop)
        .expect("PID;OFF recovery");
    assert!(!ctrl.safety().is_emergency_active());
}

// ── H1: no integrator windup across latch recovery ──

#[test]
fn pid_integrator_does_not_wind_up_across_latch_recovery() {
    // H1: regulate on target, hold an internal latch 60 s with BT sagging,
    // then recover with PID;OFF + START. The integrator must NOT jump by
    // error × latch-duration (≈ 600 °C·s) in the first post-recovery tick.
    let mut ctrl = make_control();
    let _ = ctrl.process_artisan_command(ArtisanCommand::StartRoast);
    assert!(ctrl.get_status().pid_enabled);

    let t0 = Instant::from_millis(2_000_000);
    ctrl.status_mut().last_command_received_at_ms = t0.as_millis();
    for i in 0..6u64 {
        let t = Instant::from_millis(t0.as_millis() + i * 310);
        ctrl.update_temperatures(225.0, 245.0, t).unwrap();
        let _ = ctrl.update_control(t);
    }
    let i_before = ctrl.dispatch().pid_integrator_value();

    // Internal latch (heater cut, BT sags to 215 °C over 60 s). While
    // latched the PID never computes, so its timing goes stale by the
    // whole hold — the exact H1 setup.
    let _ = ctrl.emergency_shutdown("repro latch");
    assert!(ctrl.safety().is_emergency_active());
    for i in 0..200u64 {
        let t = Instant::from_millis(t0.as_millis() + 2000 + i * 310);
        ctrl.update_temperatures(215.0, 235.0, t).unwrap();
        let _ = ctrl.update_control(t);
    }

    // Recovery with PID;OFF (the only sanctioned un-latch), then START to
    // re-arm the PID. The integrator must not jump across the latch hold.
    ctrl.process_artisan_command(ArtisanCommand::Stop)
        .expect("PID;OFF recovery");
    let r = ctrl.process_artisan_command(ArtisanCommand::StartRoast);
    assert!(r.is_ok(), "START after PID;OFF must succeed: {:?}", r);
    assert!(ctrl.get_status().pid_enabled);

    let t_rec = Instant::from_millis(t0.as_millis() + 2000 + 200 * 310 + 310);
    ctrl.status_mut().last_command_received_at_ms = t_rec.as_millis();
    ctrl.update_temperatures(215.0, 235.0, t_rec).unwrap();
    let _ = ctrl.update_control(t_rec);
    let i_after = ctrl.dispatch().pid_integrator_value();

    assert!(
        (i_after - i_before).abs() < 50.0,
        "H1: integrator jump across a 60 s latch must stay small, before={:.1} after={:.1}",
        i_before,
        i_after
    );
    // With BT 10 °C below SV the P-term alone asks ~20 % — nowhere near a
    // windup-pinned 100 %.
    assert!(
        ctrl.last_desired_heater_output() < 90.0,
        "H1: first post-recovery output must be sane, got {:.1}%",
        ctrl.last_desired_heater_output()
    );
}

#[test]
fn heater_command_works_after_rearm() {
    let heater = StubHeater::new();
    heater.set_status(SsrHardwareStatus::NotDetected);
    let mut ctrl = make_control_with_stubs(heater, StubFan::new());

    let r = ctrl.process_artisan_command(ArtisanCommand::Stop);
    assert!(r.is_ok());

    let heater_after = ctrl.process_artisan_command(ArtisanCommand::SetHeater(50));
    assert!(
        heater_after.is_ok(),
        "heater command must be accepted after re-arm: {:?}",
        heater_after
    );
}

#[test]
fn stream_command_toggles_telemetry() {
    let mut ctrl = make_control();
    assert!(!ctrl.get_output_manager().is_continuous_enabled());

    ctrl.process_artisan_command(ArtisanCommand::SetStreaming(true))
        .expect("STREAM;ON succeeds");
    assert!(ctrl.get_output_manager().is_continuous_enabled());

    ctrl.process_artisan_command(ArtisanCommand::SetStreaming(false))
        .expect("STREAM;OFF succeeds");
    assert!(!ctrl.get_output_manager().is_continuous_enabled());
}

#[test]
fn control_commands_do_not_auto_enable_telemetry() {
    let mut ctrl = make_control();

    ctrl.process_artisan_command(ArtisanCommand::SetHeater(50))
        .expect("OT1 succeeds");
    assert!(!ctrl.get_output_manager().is_continuous_enabled());

    ctrl.process_artisan_command(ArtisanCommand::SetFan(60))
        .expect("OT2 succeeds");
    assert!(!ctrl.get_output_manager().is_continuous_enabled());

    ctrl.process_artisan_command(ArtisanCommand::StartRoast)
        .expect("START succeeds");
    assert!(!ctrl.get_output_manager().is_continuous_enabled());

    ctrl.process_artisan_command(ArtisanCommand::SetTargetTemp(200.0))
        .expect("PID;SV succeeds");
    assert!(!ctrl.get_output_manager().is_continuous_enabled());
}

#[test]
fn stop_clears_telemetry_stream() {
    let mut ctrl = make_control();
    ctrl.process_artisan_command(ArtisanCommand::SetStreaming(true))
        .expect("STREAM;ON succeeds");
    assert!(ctrl.get_output_manager().is_continuous_enabled());

    ctrl.process_artisan_command(ArtisanCommand::Stop)
        .expect("OFF succeeds");
    assert!(
        !ctrl.get_output_manager().is_continuous_enabled(),
        "STOP clears the session-scoped STREAM state"
    );
}

#[test]
fn stream_accepted_while_latched() {
    let mut ctrl = make_control();
    let _ = ctrl.process_artisan_command(ArtisanCommand::EmergencyStop);
    assert!(ctrl.safety().is_emergency_active());

    let r = ctrl.process_artisan_command(ArtisanCommand::SetStreaming(true));
    assert!(
        r.is_ok(),
        "STREAM;ON must be accepted while latched: {:?}",
        r
    );
    assert!(ctrl.get_output_manager().is_continuous_enabled());
}

// ── RoR guard must not fire during empty-drum PREHEAT ─

#[test]
fn ror_guard_skipped_in_preheat_empty_drum() {
    // An empty drum with a low-mass BT probe heats faster than
    // MAX_BT_RATE_OF_RISE during PREHEAT. The guard is gated to
    // `Heating`/`Stable`, so it must not fire there.
    let mut ctrl = make_control();

    // Drive PREHEAT (state -> Preheating, PID enabled).
    let r = ctrl.process_artisan_command(ArtisanCommand::Preheat(180.0));
    assert!(r.is_ok());
    assert_eq!(ctrl.get_state(), RoasterState::Preheating);

    // Inject two samples ~0.8s apart with a 1.0 °C jump → 1.25 °C/s,
    // well above MAX_BT_RATE_OF_RISE (0.75 °C/s). The derivative filter
    // (α=0.3) will produce a non-zero rate that exceeds the limit. The
    // guard must NOT fire in Preheating.
    let t0 = Instant::from_millis(0);
    let t1 = Instant::from_millis(800);
    ctrl.update_temperatures(150.0, 120.0, t0).unwrap();
    // Run one control tick so the filter seeds `last_pv_sample`.
    let _ = ctrl.update_control(t0);
    ctrl.update_temperatures(151.0, 120.0, t1).unwrap();
    let out = ctrl.update_control(t1);

    assert!(
        out.is_ok(),
        "RoR guard must not trigger emergency in Preheating: {:?}",
        out
    );
    assert_ne!(
        ctrl.get_state(),
        RoasterState::Error,
        "Preheating must not flip to Error from a RoR transient"
    );
}

// ── START swallowed after PID;SV / OT1 in Idle ───────────

#[test]
fn start_after_pid_sv_in_idle_starts_roast() {
    // (T1, audit 2026-12-09) `PID;SV` in Idle only stores the setpoint; the
    // state-based gate must take the full handoff when the state is Idle,
    // fixing `profile_start_time` so the temporal backstops activate.
    let mut ctrl = make_control();

    // Pre-condition (T1, audit 2026-12-09): PID;SV in Idle only stores the
    // setpoint — PID stays off, state stays Idle.
    let r = ctrl.process_artisan_command(ArtisanCommand::SetTargetTemp(200.0));
    assert!(r.is_ok());
    assert!(!ctrl.get_status().pid_enabled);
    assert_eq!(ctrl.get_state(), RoasterState::Idle);

    // START must now perform the handoff, not be ignored.
    let r = ctrl.process_artisan_command(ArtisanCommand::StartRoast);
    assert!(r.is_ok());
    assert_eq!(ctrl.get_state(), RoasterState::Heating);
    // `enable_pid_control` is called from the START handoff, so PID is
    // the active mode (pid_enabled=true, artisan_control=false by design
    // — see `dispatch.enable_pid` setting it false).
    assert!(
        ctrl.get_status().pid_enabled,
        "START must enable PID control"
    );
    assert!(
        ctrl.profile_start_time.is_some(),
        "START must fix profile_start_time so MAX_ROAST_TIME/comms-idle activate"
    );
}

#[test]
fn start_after_ot1_in_idle_starts_roast() {
    // `OT1` enables `artisan_control` in Idle (manual heater). START must
    // take the full handoff.
    let mut ctrl = make_control();

    let r = ctrl.process_artisan_command(ArtisanCommand::SetHeater(40));
    assert!(r.is_ok());
    assert!(ctrl.get_status().artisan_control);
    assert_eq!(ctrl.get_state(), RoasterState::Idle);

    let r = ctrl.process_artisan_command(ArtisanCommand::StartRoast);
    assert!(r.is_ok());
    assert_eq!(ctrl.get_state(), RoasterState::Heating);
    assert!(ctrl.profile_start_time.is_some());
}

#[test]
fn start_during_active_roast_is_ignored() {
    // Regression guard: the state-based gate must still ignore a second
    // START that arrives during an active roast.
    let mut ctrl = make_control();
    let r = ctrl.process_artisan_command(ArtisanCommand::StartRoast);
    assert!(r.is_ok());
    assert_eq!(ctrl.get_state(), RoasterState::Heating);
    let first_start = ctrl.profile_start_time;

    let r = ctrl.process_artisan_command(ArtisanCommand::StartRoast);
    assert!(r.is_ok());
    assert_eq!(ctrl.get_state(), RoasterState::Heating);
    // START ignored keeps the ORIGINAL start time — a second START must
    // not silently restart the roast clock.
    assert_eq!(ctrl.profile_start_time, first_start);
}

// ── Temporal backstops protect manual mode too ──────────

#[test]
fn read_command_refreshes_comms_idle_timer() {
    let mut ctrl = make_control();
    ctrl.status_mut().last_command_received_at_ms = 1_000;

    let now = Instant::from_millis(20_000);
    ctrl.process_artisan_command_at(ArtisanCommand::ReadStatus, now)
        .expect("READ must be accepted");

    assert_eq!(ctrl.get_status().last_command_received_at_ms, 20_000);
}

#[test]
fn comms_idle_protects_manual_mode_when_heater_energized() {
    // In pure Artisan-manual mode (OT1 from a slider, no START) the state
    // stays Idle. The physical gate (heater_energized || roast_active) must
    // trigger the comms-idle emergency even from Idle.
    let mut ctrl = make_control();

    // Energize the heater via OT1 in Idle. After the guarded heater write
    // `status.ssr_output` reflects the commanded percentage.
    let r = ctrl.process_artisan_command(ArtisanCommand::SetHeater(80));
    assert!(r.is_ok());
    assert!(
        ctrl.get_status().ssr_output > 0.0,
        "test precondition: heater must actually be energized"
    );
    assert_eq!(ctrl.get_state(), RoasterState::Idle);

    // Backdate last_command_received_at_ms so the idle window is exceeded.
    // Use a large fixed `now` (NOT `Instant::now()`): the host driver's
    // baseline starts at process boot, so early tests see `now.as_millis()`
    // well below COMMS_IDLE_TIMEOUT_MS (15 s), which would make
    // `saturating_sub` clamp to zero and the comms-idle check never trip.
    let now = Instant::from_millis(60_000);
    let backdated = Instant::from_millis(
        60_000u64.saturating_sub(crate::config::constants::COMMS_IDLE_TIMEOUT_MS + 1000),
    )
    .as_millis();
    ctrl.status_mut().last_command_received_at_ms = backdated;

    let out = ctrl.update_control(now);
    // `emergency_shutdown` always returns `Err` (the actuator's
    // `emergency_shutdown` ends with `Err(RoasterError::EmergencyShutdown)`),
    // so `update_control`'s `emergency_shutdown(...)?` early-returns with
    // that Err. The relevant assertion is the side-effect (latch armed), not
    // the return value, so `let _ = out;` covers both Ok and Err.
    let _ = out;
    assert!(
        ctrl.safety().is_emergency_active(),
        "Comms-idle must trigger an emergency when the heater is energized in Idle"
    );
}

#[test]
fn comms_idle_does_not_trigger_when_idle_and_heater_off() {
    // Regression guard: the physical gate must NOT over-trigger and
    // spuriously shut down an idle, cold roaster that has simply been
    // quiet for a while (the common pre-roast waiting state).
    let mut ctrl = make_control();
    let now = Instant::from_millis(60_000);
    let backdated = Instant::from_millis(
        60_000u64.saturating_sub(crate::config::constants::COMMS_IDLE_TIMEOUT_MS + 5000),
    )
    .as_millis();
    ctrl.status_mut().last_command_received_at_ms = backdated;
    ctrl.status_mut().ssr_output = 0.0;

    let _ = ctrl.update_control(now);
    assert!(
        !ctrl.safety().is_emergency_active(),
        "Idle + heater off must NOT trigger comms-idle, even after a long quiet period"
    );
}

// ── #DUMP queue clears, survives full rings, re-pushes ───────

#[test]
fn handle_dump_log_clears_previous_dump() {
    // A second `#DUMP` request must not splice two partial dumps together.
    // `handle_dump_log` starts by clearing the deque.
    let mut ctrl = make_control();
    // Start a roast and stop it so the logger has at least one row.
    crate::logging::roast_logger::start_roast(embassy_time::Instant::now());
    crate::logging::roast_logger::log_sample(
        crate::logging::roast_logger::LogSampleData {
            bt: 100.0,
            et: 90.0,
            heater: 50.0,
            fan: 30.0,
            target: 200.0,
            ror: 0.0,
        },
        embassy_time::Instant::now(),
    );
    let r = ctrl.process_artisan_command(ArtisanCommand::DumpLog);
    assert!(r.is_ok());
    // Drain the queue fully.
    while ctrl.take_dump_row().is_some() {}
    // Request a second dump — the deque was cleared, so only this dump's
    // rows come out. If clear() had been skipped, the first dump's rows
    // would still be queued and the second call would append on top.
    // We assert the count after the second dump is small (one header row
    // in the dump string + any data rows — but the logger is still
    // active and the buffer holds 1 row, so the queue should be small,
    // not 2× the first call).
    let r = ctrl.process_artisan_command(ArtisanCommand::DumpLog);
    assert!(r.is_ok());
    let second_count = core::cell::Cell::new(0usize);
    while ctrl.take_dump_row().is_some() {
        second_count.set(second_count.get() + 1);
    }
    // The dump for a single-row buffer is "#DUMP <header>\n<row>\n" which
    // `handle_dump_log` splits into 2 non-empty lines (header + row).
    assert_eq!(
        second_count.get(),
        2,
        "second dump should have 2 rows (header + 1 data), not spliced with the first"
    );
    // Clean up the logger state so other tests are unaffected.
    crate::logging::roast_logger::stop_roast();
}

#[test]
fn start_clears_dump_pending() {
    // A START drops any in-flight dump so it does not bleed into the new
    // roast's live telemetry.
    let mut ctrl = make_control();
    // Seed the deque with a sentinel row (skip the real logger path).
    let row = heapless::String::<{ crate::logging::roast_logger::DUMP_ROW_CAPACITY }>::try_from(
        "sentinel-row",
    )
    .unwrap();
    ctrl.push_dump_row_front(row);
    assert!(ctrl.take_dump_row().is_some(), "sentinel row is queued");

    // Re-seed and start a roast.
    let row = heapless::String::<{ crate::logging::roast_logger::DUMP_ROW_CAPACITY }>::try_from(
        "sentinel-row-2",
    )
    .unwrap();
    ctrl.push_dump_row_front(row);
    let r = ctrl.process_artisan_command(ArtisanCommand::StartRoast);
    assert!(r.is_ok());
    assert!(
        ctrl.take_dump_row().is_none(),
        "START must clear the pending #DUMP queue"
    );
}

#[test]
fn push_dump_row_front_preserves_fifo_order() {
    // Re-pushing a row to the front when the output channel is full must keep
    // FIFO order — the row is retried next, before any row that was already
    // behind it.
    let mut ctrl = make_control();
    ctrl.push_dump_row_front(
        heapless::String::<{ crate::logging::roast_logger::DUMP_ROW_CAPACITY }>::try_from("a")
            .unwrap(),
    );
    ctrl.push_dump_row_front(
        heapless::String::<{ crate::logging::roast_logger::DUMP_ROW_CAPACITY }>::try_from("b")
            .unwrap(),
    );
    // front = "b","a" so pop_front gives "b" first, then "a".
    assert_eq!(ctrl.take_dump_row().unwrap().as_str(), "b");
    assert_eq!(ctrl.take_dump_row().unwrap().as_str(), "a");
}

// ── PREHEAT drops the cooldown latch ──────────────────────

#[test]
fn preheat_drops_cooling_latch() {
    // `OFF` at a high BT arms the cooldown latch (fan 100 %). PREHEAT is a
    // deliberate re-energize, so it must also clear the latch — otherwise the
    // PID would heat against maximum airflow for the whole preheat, and since
    // the heater keeps BT > COOLING_RELEASE_BEAN_TEMP_C the latch could never
    // auto-release.
    let mut ctrl = make_control();

    // Simulate a STOP having latched cooldown: set the latch directly via
    // the field-touchable path the production STOP uses. EmergencyStop arms
    // the SAFETY latch. Use the Artisan `Stop` handler (`PID;OFF`) so
    // `cooling_active = true` and the safety latch is cleared.
    let r = ctrl.process_artisan_command(ArtisanCommand::Stop);
    assert!(r.is_ok());
    // The field is private; assert through the observable effect: a
    // subsequent `update_control` would force the fan to 100 % while the
    // latch is active. We instead assert the post-PREHEAT behaviour
    // directly via a status snapshot once PREHEAT clears the latch.
    // PREHEAT transitions to Preheating and must drop the latch.
    let r = ctrl.process_artisan_command(ArtisanCommand::Preheat(180.0));
    assert!(r.is_ok());
    assert_eq!(ctrl.get_state(), RoasterState::Preheating);
    // After PREHEAT we can re-arm the latch via STOP and observe that
    // PREHEAT clears it again — i.e. the test is reproducible.
    let _ = ctrl.process_artisan_command(ArtisanCommand::Stop);
    let _ = ctrl.process_artisan_command(ArtisanCommand::Preheat(180.0));
    assert_eq!(ctrl.get_state(), RoasterState::Preheating);
    // The fan selector in `update_control` is the assertion surface: if
    // the latch were still armed, the fan would be forced to 100 % and
    // append_crlf-style telemetry would show fan_output=100 after a tick.
    // Run a tick with a finite, sub-60 °C BT so the latch's BT<60 self-
    // release cannot mask the PREHEAT effect.
    ctrl.status_mut().bean_temp = 25.0;
    ctrl.status_mut().env_temp = 25.0;
    let _ = ctrl.update_control(Instant::from_millis(1_000));
    // With the latch cleared by PREHEAT and BT well below 60 °C, the fan
    // must NOT be clamped to 100 % by the cooldown path.
    assert_ne!(
        ctrl.get_status().fan_output,
        100.0,
        "PREHEAT must drop the cooldown latch (fan not forced to 100 %)"
    );
}

// ── OFF+START preserves the fan profile ──────────────────

#[test]
fn off_start_preserves_fan_profile() {
    // `stop_streaming` keeps `fan_profile`, symmetric with the temperature
    // profile (which survives OFF). An `OFF` → `START` flow must not silently
    // wipe the fan profile and force the operator to re-send `FANPROFILE`.
    // The cooldown latch already takes precedence over the fan profile in the
    // fan selector, and clearing `profile_start_time` already disables
    // interpolation during cooldown.
    // We thread a fan profile in via the private field (tests are inside
    // the module) and assert STOP does NOT erase it.
    use crate::config::constants::{FanProfile, FanSetpoint, MAX_PROFILE_SETPOINTS};

    let mut ctrl = make_control();

    // Seed a single-setpoint fan profile (target 33 % throughout).
    let mut setpoints = heapless::Vec::<FanSetpoint, MAX_PROFILE_SETPOINTS>::new();
    let _ = setpoints.push(FanSetpoint {
        time_secs: 0,
        fan_speed: 33,
    });
    let profile = FanProfile { setpoints };
    ctrl.fan_profile = Some(profile);
    assert!(
        ctrl.fan_profile.is_some(),
        "test precondition: profile loaded"
    );

    // STOP/OFF must NOT clear the fan profile.
    let _ = ctrl.process_artisan_command(ArtisanCommand::Stop);
    assert!(
        ctrl.fan_profile.is_some(),
        "V2-13: STOP must NOT erase the loaded fan profile"
    );
    // Sanity: profile_start_time WAS cleared (interpolation off during
    // cooldown), but the profile itself survives.
    assert!(ctrl.profile_start_time.is_none());

    // The next START re-energizes and re-fixes profile_start_time; the
    // fan profile remains available for the fan selector.
    let _ = ctrl.process_artisan_command(ArtisanCommand::StartRoast);
    assert_eq!(ctrl.get_state(), RoasterState::Heating);
    assert!(
        ctrl.fan_profile.is_some(),
        "V2-13: fan profile must survive the OFF → START cycle"
    );
    assert!(ctrl.profile_start_time.is_some());
}

// ── Legacy RoR guard must not apply BT threshold to ET ──

#[test]
fn pid_channel_1_does_not_trigger_legacy_ror() {
    // With `PID;CHAN;1` (ET as PV), the legacy `check_rate_of_rise` consumes
    // `status.derivative_rate` — which `refresh_filtered_derivative` feeds
    // from the ACTIVE PV (ET). The 0.75 °C/s threshold calibrated for the
    // sluggish BT must not abort a healthy roast ~1 s into Heating.
    // Reproduce: CHAN;1, ET climbing ~1 °C/s for 5 ticks in Heating → no
    // emergency. The BT-only `check_bt_rate` guard (fed by
    // `refresh_bt_guard_derivative`) is what protects this configuration.
    let mut ctrl = make_control();
    let r = ctrl.process_artisan_command(ArtisanCommand::SetPidChannel(1));
    assert!(r.is_ok());
    let r = ctrl.process_artisan_command(ArtisanCommand::StartRoast);
    assert!(r.is_ok());
    assert_eq!(ctrl.get_state(), RoasterState::Heating);
    assert_eq!(ctrl.get_status().pid_channel, 1);

    // Seed the sample pair, then climb ET ~0.31 °C per 310 ms tick
    // (≈ 1.0 °C/s — well above MAX_BT_RATE_OF_RISE) while BT stays flat.
    let t0 = Instant::from_millis(1000);
    ctrl.update_temperatures(150.0, 150.0, t0).unwrap();
    let _ = ctrl.update_control(t0);
    let mut et = 151.0;
    let mut now = Instant::from_millis(1310);
    for _ in 0..5 {
        ctrl.update_temperatures(150.0, et, now).unwrap();
        let out = ctrl.update_control(now);
        assert!(
            out.is_ok(),
            "P1: healthy ET heat-up under CHAN;1 must not trip the legacy RoR guard at {:?}: {:?}",
            now,
            out
        );
        assert_ne!(
            ctrl.get_state(),
            RoasterState::Error,
            "P1: CHAN;1 must not flip to Error from a healthy ET heat-up"
        );
        et += 0.31;
        now = Instant::from_millis(now.as_millis() + 310);
    }
}

// ── START/PREHEAT require PID;OFF after the STOP latch ─────────

#[test]
fn start_after_stop_requires_pid_off_recovery() {
    // `STOP` (→ EmergencyStop) arms the emergency latch. S2: START must NOT
    // clear it; only `PID;OFF` (→ ArtisanCommand::Stop) recovers.
    let mut ctrl = make_control();
    let r = ctrl.process_artisan_command(ArtisanCommand::EmergencyStop);
    assert!(r.is_ok(), "STOP path must arm the latch");
    assert!(ctrl.safety().is_emergency_active());
    assert!(ctrl.get_status().fault_condition);
    assert_eq!(ctrl.get_state(), RoasterState::Error);

    let r = ctrl.process_artisan_command(ArtisanCommand::StartRoast);
    assert!(
        matches!(
            r,
            Err(RoasterError::InvalidState {
                source: Some("fault_condition_active")
            })
        ),
        "START must be rejected while latched: {:?}",
        r
    );
    assert!(ctrl.safety().is_emergency_active());

    // `PID;OFF` is the sanctioned recovery...
    ctrl.process_artisan_command(ArtisanCommand::Stop)
        .expect("PID;OFF recovery");
    assert!(!ctrl.safety().is_emergency_active());
    assert!(!ctrl.get_status().fault_condition);

    // ...and START then begins a fresh roast.
    let r = ctrl.process_artisan_command(ArtisanCommand::StartRoast);
    assert!(r.is_ok(), "START after PID;OFF must be accepted: {:?}", r);
    assert_eq!(ctrl.get_state(), RoasterState::Heating);
    assert!(
        ctrl.profile_start_time.is_some(),
        "recovered roast must have a profile clock"
    );
}

#[test]
fn preheat_after_stop_requires_pid_off_recovery() {
    // S2: PREHEAT is likewise not a recovery path.
    let mut ctrl = make_control();
    let _ = ctrl.process_artisan_command(ArtisanCommand::EmergencyStop);
    assert!(ctrl.safety().is_emergency_active());

    let r = ctrl.process_artisan_command(ArtisanCommand::Preheat(180.0));
    assert!(
        matches!(
            r,
            Err(RoasterError::InvalidState {
                source: Some("fault_condition_active")
            })
        ),
        "PREHEAT must be rejected while latched: {:?}",
        r
    );
    assert!(ctrl.safety().is_emergency_active());

    ctrl.process_artisan_command(ArtisanCommand::Stop)
        .expect("PID;OFF recovery");
    let r = ctrl.process_artisan_command(ArtisanCommand::Preheat(180.0));
    assert!(r.is_ok(), "PREHEAT after PID;OFF must be accepted: {:?}", r);
    assert_eq!(ctrl.get_state(), RoasterState::Preheating);
    assert!(!ctrl.safety().is_emergency_active());
    assert!(!ctrl.get_status().fault_condition);
}

// ── RoR guard arms for PID;SV from Idle ───────────────

#[test]
fn pid_sv_in_idle_energizes_with_ror_guard() {
    // (T1, audit 2026-12-09) `PID;SV` from Idle only stores the setpoint;
    // `PID;ON` enables the PID (state stays Idle) and the heater heats toward
    // the setpoint. The guard arms on (Idle && pid_enabled && heater_energized):
    // BT climbing at 1.6 °C/s (hard band, > 1.0 °C/s) for 3 ticks → emergency
    // shutdown.
    let mut ctrl = make_control();
    let r = ctrl.process_artisan_command(ArtisanCommand::SetTargetTemp(200.0));
    assert!(r.is_ok());
    // T1 (audit 2026-12-09): PID;SV only stores the setpoint; PID;ON enables.
    assert!(!ctrl.get_status().pid_enabled);
    ctrl.process_artisan_command(ArtisanCommand::PidOn)
        .expect("PID;ON");
    assert!(ctrl.get_status().pid_enabled);

    // Tick 0: seed a fresh reading; the PID (Kp=2, error=50) drives the
    // heater to saturation, so ssr_output must be > 0 afterwards.
    let t0 = Instant::from_millis(60_000);
    ctrl.status_mut().last_command_received_at_ms = t0.as_millis();
    ctrl.update_temperatures(150.0, 120.0, t0).unwrap();
    let _ = ctrl.update_control(t0);
    assert!(
        ctrl.get_status().ssr_output > 0.0,
        "test precondition: PID;SV in Idle must energize the heater"
    );

    // BT climbs ~1.6 °C/s (0.5 °C per 310 ms tick) toward the target.
    // After the EMA filter warms up, the derivative exceeds the hard band
    // (> 1.0 °C/s) for 3 consecutive ticks → the guard must abort.
    let mut bt = 150.5;
    let mut now = Instant::from_millis(60_310);
    for _ in 0..6 {
        ctrl.update_temperatures(bt, 120.0, now).unwrap();
        let _ = ctrl.update_control(now);
        bt += 0.5;
        now = Instant::from_millis(now.as_millis() + 310);
    }
    assert!(
        ctrl.safety().is_emergency_active(),
        "P4: unsupervised PID;SV heater in Idle with BT rising at 1.6 °C/s must abort"
    );
    assert_eq!(ctrl.get_state(), RoasterState::Error);
}

#[test]
fn pid_sv_in_idle_does_not_abort_on_healthy_bt() {
    // Regression guard for the Idle extension: a healthy BT drift (< 0.75 °C/s)
    // under PID;SV from Idle must NOT trip the guard.
    let mut ctrl = make_control();
    let _ = ctrl.process_artisan_command(ArtisanCommand::SetTargetTemp(200.0));
    let t0 = Instant::from_millis(70_000);
    ctrl.status_mut().last_command_received_at_ms = t0.as_millis();
    ctrl.update_temperatures(150.0, 120.0, t0).unwrap();
    let _ = ctrl.update_control(t0);

    let mut bt = 150.1;
    let mut now = Instant::from_millis(70_310);
    for _ in 0..8 {
        ctrl.update_temperatures(bt, 120.0, now).unwrap();
        let _ = ctrl.update_control(now);
        bt += 0.1; // ~0.32 °C/s — comfortably below the 0.75 °C/s limit
        now = Instant::from_millis(now.as_millis() + 310);
    }
    assert!(
        !ctrl.safety().is_emergency_active(),
        "P4: a healthy <0.75 °C/s drift under PID;SV in Idle must not abort"
    );
    assert_ne!(ctrl.get_state(), RoasterState::Error);
}

// ── Probe-stuck detector ──────────────────────────────

#[test]
fn probe_stuck_pid_mode_fires_after_flat_bt() {
    // In firmware-PID mode the detector keeps the single-stage latch at
    // PROBE_STUCK_TIMEOUT_SECS (120 s): a flat PV FAR from the setpoint while
    // the loop is chasing it is a control hazard (a shorted TC reads flat
    // ~0 °C — a VALID temperature with no MAX31856 fault bit).
    let mut ctrl = make_control();
    let _ = ctrl.process_artisan_command(ArtisanCommand::SetTargetTemp(200.0));
    // T1 (audit 2026-12-09): PID;SV only stores the setpoint; PID;ON enables.
    let _ = ctrl.process_artisan_command(ArtisanCommand::PidOn);
    // High proportional gain with zero integral: BT far from the target
    // saturates the output, guaranteeing the arm-gate precondition.
    let _ = ctrl.process_artisan_command(ArtisanCommand::SetPidGain(300.0, 0.0, 0.0));

    let t0 = Instant::from_millis(300_000);
    // Pretend the commands arrived at t0 so the comms-idle backstop
    // does not fire instead of the probe detector.
    ctrl.status_mut().last_command_received_at_ms = t0.as_millis();
    ctrl.update_temperatures(0.0, 25.0, t0).unwrap();
    let _ = ctrl.update_control(t0); // arms the baseline on the first PID tick
    assert!(
        ctrl.get_status().ssr_output > 0.0,
        "test precondition: PID chasing a far target must energize the heater"
    );
    assert!(ctrl.get_status().pid_enabled);

    let t1 = Instant::from_millis(
        300_000 + crate::config::constants::PROBE_STUCK_TIMEOUT_SECS * 1000 + 1000,
    );
    ctrl.status_mut().last_command_received_at_ms = t1.as_millis();
    ctrl.update_temperatures(0.0, 25.0, t1).unwrap();
    let _ = ctrl.update_control(t1);

    assert!(
        ctrl.safety().is_emergency_active(),
        "P5: flat BT far from the PID target must latch at the 120 s threshold"
    );
    assert_eq!(ctrl.get_state(), RoasterState::Error);
}

#[test]
fn probe_stuck_manual_mode_two_stage_warns_then_latches() {
    // Manual / Artisan software-PID mode is two-stage. At
    // PROBE_STUCK_TIMEOUT_SECS (120 s) the detector must NOT latch — a
    // legitimately slow finish can hold BT < 1 °C for 2 min at low duty. Only
    // after PROBE_STUCK_MANUAL_LATCH_SECS (300 s) of continuous flat BT does
    // the emergency latch fire, keeping the dead-probe backstop closed.
    let mut ctrl = make_control();
    let _ = ctrl.process_artisan_command(ArtisanCommand::SetHeater(80));
    assert!(
        ctrl.get_status().ssr_output > 0.0,
        "test precondition: manual heater must be energized"
    );
    assert!(!ctrl.get_status().pid_enabled);

    let t0 = Instant::from_millis(300_000);
    ctrl.status_mut().last_command_received_at_ms = t0.as_millis();
    ctrl.update_temperatures(0.0, 25.0, t0).unwrap();
    let _ = ctrl.update_control(t0); // arms the baseline

    // Stage 1: past the 120 s warning threshold — no latch.
    let t1 = Instant::from_millis(
        300_000 + crate::config::constants::PROBE_STUCK_TIMEOUT_SECS * 1000 + 1000,
    );
    ctrl.status_mut().last_command_received_at_ms = t1.as_millis();
    ctrl.update_temperatures(0.0, 25.0, t1).unwrap();
    let _ = ctrl.update_control(t1);

    assert!(
        !ctrl.safety().is_emergency_active(),
        "A-TC4-C: manual mode must NOT latch at the 120 s warning threshold"
    );
    assert_ne!(ctrl.get_state(), RoasterState::Error);

    // Stage 2: past the 300 s latch threshold — real latch.
    let t2 = Instant::from_millis(
        300_000 + crate::config::constants::PROBE_STUCK_MANUAL_LATCH_SECS * 1000 + 1000,
    );
    ctrl.status_mut().last_command_received_at_ms = t2.as_millis();
    ctrl.update_temperatures(0.0, 25.0, t2).unwrap();
    let _ = ctrl.update_control(t2);

    assert!(
        ctrl.safety().is_emergency_active(),
        "A-TC4-C: manual mode must latch at the 300 s threshold"
    );
    assert_eq!(ctrl.get_state(), RoasterState::Error);
}

#[test]
fn probe_stuck_detector_does_not_fire_on_moving_bt() {
    // A live probe that moves ≥ PROBE_STUCK_VARIATION_C within the window
    // must NOT trip the detector.
    let mut ctrl = make_control();
    let _ = ctrl.process_artisan_command(ArtisanCommand::SetHeater(80));
    let t0 = Instant::from_millis(400_000);
    ctrl.status_mut().last_command_received_at_ms = t0.as_millis();
    ctrl.update_temperatures(40.0, 25.0, t0).unwrap();
    let _ = ctrl.update_control(t0);

    let t1 = Instant::from_millis(
        400_000 + crate::config::constants::PROBE_STUCK_TIMEOUT_SECS * 1000 + 1000,
    );
    ctrl.status_mut().last_command_received_at_ms = t1.as_millis();
    ctrl.update_temperatures(42.0, 25.0, t1).unwrap(); // moved +2 °C
    let _ = ctrl.update_control(t1);

    assert!(
        !ctrl.safety().is_emergency_active(),
        "P5: a probe that moved ≥ 1 °C must not trip the detector"
    );
    assert_ne!(ctrl.get_state(), RoasterState::Error);
}

#[test]
fn probe_stuck_does_not_fire_when_regulating_near_target() {
    // A healthy roast in steady state holds BT nearly flat BY DESIGN (the
    // PID's job), and on a cold ambient / big drum the equilibrium duty
    // can sit at or above 50 %. The detector must
    // disarm within PROBE_STUCK_TARGET_MARGIN_C of the setpoint —
    // otherwise a stable roast at ≥50 % duty trips a FALSE "Probe stuck"
    // emergency.
    let mut ctrl = make_control();
    let _ = ctrl.process_artisan_command(ArtisanCommand::SetTargetTemp(200.0));
    // T1 (audit 2026-12-09): PID;SV only stores the setpoint; PID;ON enables.
    let _ = ctrl.process_artisan_command(ArtisanCommand::PidOn);
    // High proportional gain with zero integral: the output is purely
    // proportional, so BT parked 0.2 °C under the target yields a
    // STEADY ≥ 50 % duty with a FLAT BT — the exact steady-state regime
    // the margin exists to protect.
    let _ = ctrl.process_artisan_command(ArtisanCommand::SetPidGain(300.0, 0.0, 0.0));

    let t0 = Instant::from_millis(900_000);
    ctrl.status_mut().last_command_received_at_ms = t0.as_millis();
    ctrl.update_temperatures(199.8, 25.0, t0).unwrap();
    let _ = ctrl.update_control(t0);
    assert!(
        ctrl.get_status().ssr_output >= 50.0,
        "test precondition: steady-state duty must be ≥ 50 % \
             (got {:.1}%)",
        ctrl.get_status().ssr_output
    );

    let t1 = Instant::from_millis(
        900_000 + crate::config::constants::PROBE_STUCK_TIMEOUT_SECS * 1000 + 1000,
    );
    ctrl.status_mut().last_command_received_at_ms = t1.as_millis();
    ctrl.update_temperatures(199.8, 25.0, t1).unwrap(); // flat, near target
    let _ = ctrl.update_control(t1);

    assert!(
        !ctrl.safety().is_emergency_active(),
        "P5: a flat BT within the target margin while PID-regulating must not trip"
    );
    assert_ne!(ctrl.get_state(), RoasterState::Error);
}

// ── MAX_ROAST_TIME must not run during PREHEAT ────────

#[test]
fn preheat_does_not_count_toward_max_roast_time() {
    // The 30-min cap must NOT run during Preheating — big drums legitimately
    // preheat for over half an hour.
    let mut ctrl = make_control();
    let r = ctrl.process_artisan_command(ArtisanCommand::Preheat(180.0));
    assert!(r.is_ok());
    assert_eq!(ctrl.get_state(), RoasterState::Preheating);

    let t0 = Instant::from_millis(500_000);
    ctrl.status_mut().last_command_received_at_ms = t0.as_millis();
    ctrl.update_temperatures(25.0, 25.0, t0).unwrap();
    let _ = ctrl.update_control(t0);
    // Second tick: `heater_energized` only sees the output applied on
    // tick 0, so the heat-session clock arms here.
    let t1 = Instant::from_millis(500_310);
    ctrl.status_mut().last_command_received_at_ms = t1.as_millis();
    ctrl.update_temperatures(25.5, 25.5, t1).unwrap();
    let _ = ctrl.update_control(t1);
    assert!(
        ctrl.get_status().ssr_output > 0.0,
        "test precondition: preheat heater must be energized"
    );
    assert!(
        ctrl.heat_session_start.is_some(),
        "test precondition: the heat-session clock is armed"
    );

    // Backdate the heat session past MAX_ROAST_TIME_SECS (tests are
    // in-module so the private field is reachable) and tick again at a
    // timestamp that implies ≥ 30 minutes of session time.
    ctrl.heat_session_start = Some(Instant::from_millis(100_000));
    let t_far = Instant::from_millis(2_000_000);
    ctrl.status_mut().last_command_received_at_ms = t_far.as_millis();
    // BT moves +2 °C across the gap so the P5 probe detector stays happy.
    ctrl.update_temperatures(27.0, 27.0, t_far).unwrap();
    let _ = ctrl.update_control(t_far);

    assert!(
        !ctrl.safety().is_emergency_active(),
        "P6: a preheat longer than MAX_ROAST_TIME_SECS must NOT abort"
    );
    assert_ne!(ctrl.get_state(), RoasterState::Error);
}

#[test]
fn start_resets_heat_session_clock() {
    // START drops the manual heat-session clock so the roast budget anchors
    // to `profile_start_time` from the START.
    let mut ctrl = make_control();
    let _ = ctrl.process_artisan_command(ArtisanCommand::Preheat(180.0));
    let t0 = Instant::from_millis(1000);
    ctrl.update_temperatures(25.0, 25.0, t0).unwrap();
    let _ = ctrl.update_control(t0);
    // Second tick so the heat-session clock sees the applied heater output.
    let t1 = Instant::from_millis(1310);
    ctrl.update_temperatures(25.5, 25.5, t1).unwrap();
    let _ = ctrl.update_control(t1);
    assert!(ctrl.heat_session_start.is_some());

    let r = ctrl.process_artisan_command(ArtisanCommand::StartRoast);
    assert!(r.is_ok());
    assert_eq!(ctrl.get_state(), RoasterState::Heating);
    assert!(
        ctrl.heat_session_start.is_none(),
        "P6: START must reset the heat-session clock"
    );
    assert!(ctrl.profile_start_time.is_some());
}

// ── AUDIT 2026-09-25 (BUG 1): PREHEAT during an active roast is ignored ──

#[test]
fn preheat_during_active_roast_is_ignored() {
    // A PREHEAT issued while a roast is actually active (Heating/Stable)
    // must be IGNORED exactly like START. Without the gate the state
    // degraded to `Preheating` mid-roast with the heater energized,
    // silently disarming the RoR guard, the MAX_ROAST_TIME budget and
    // charge detection while the host saw a plain Ok.
    let mut ctrl = make_control();
    ctrl.process_artisan_command(ArtisanCommand::SetTargetTemp(200.0))
        .expect("set target");
    ctrl.process_artisan_command(ArtisanCommand::StartRoast)
        .expect("start roast");
    assert_eq!(ctrl.get_state(), RoasterState::Heating);

    let r = ctrl.process_artisan_command(ArtisanCommand::Preheat(180.0));
    assert!(r.is_ok(), "ignored PREHEAT must not surface an error");
    assert_eq!(
        ctrl.get_state(),
        RoasterState::Heating,
        "PREHEAT mid-roast must not degrade the FSM out of Heating"
    );
    // The roast must stay fully armed: PID still enabled toward the START
    // target (the stored PID;SV setpoint when no profile was loaded — H12
    // only preserves a pre-set target when coming from Preheating), no fault
    // raised, clock still anchored.
    let s = ctrl.get_status();
    assert!(s.pid_enabled, "PID must stay enabled after ignored PREHEAT");
    assert!(!s.fault_condition);
    assert_eq!(
        s.target_temp, 200.0,
        "the roast target must be untouched (T1: START anchored it to the stored PID;SV)"
    );
    assert!(
        ctrl.profile_start_time.is_some(),
        "the roast clock must stay anchored"
    );
}

#[test]
fn preheat_from_idle_still_transitions_after_gate() {
    // The gate only covers Heating/Stable: the documented preheat flow from
    // Idle must still transition to Preheating.
    let mut ctrl = make_control();
    let r = ctrl.process_artisan_command(ArtisanCommand::Preheat(180.0));
    assert!(r.is_ok());
    assert_eq!(ctrl.get_state(), RoasterState::Preheating);
}

#[test]
fn preheat_from_error_state_requires_pid_off() {
    // S2: a latched device is in `Error`; PREHEAT must be rejected there and
    // only work after the explicit `PID;OFF` recovery.
    let mut ctrl = make_control();
    let _ = ctrl.emergency_shutdown("test latch");
    assert_eq!(ctrl.get_state(), RoasterState::Error);

    let r = ctrl.process_artisan_command(ArtisanCommand::Preheat(180.0));
    assert!(
        r.is_err(),
        "PREHEAT must be rejected while latched: {:?}",
        r
    );
    assert_eq!(ctrl.get_state(), RoasterState::Error);
    assert!(ctrl.safety().is_emergency_active());

    ctrl.process_artisan_command(ArtisanCommand::Stop)
        .expect("PID;OFF recovery");
    let r = ctrl.process_artisan_command(ArtisanCommand::Preheat(180.0));
    assert!(r.is_ok());
    assert_eq!(ctrl.get_state(), RoasterState::Preheating);
    assert!(!ctrl.safety().is_emergency_active());
}

// ── AUDIT 2026-09-25 (BUG 2): manual session during Preheating keeps the
// MAX_MANUAL_HEAT_SESSION_SECS budget ──────────────────────────────────────

#[test]
fn manual_session_during_preheating_keeps_manual_time_budget() {
    // H2 hole: `PREHEAT` → `OT1` (manual takeover; the PID is disabled but
    // the state STAYS `Preheating`) used to escape every time budget — the
    // Preheating exemption was written for PID preheats, not manual
    // sessions. The manual cap must apply, matching the same session
    // started from Idle.
    let mut ctrl = make_control();
    ctrl.process_artisan_command(ArtisanCommand::Preheat(200.0))
        .expect("preheat");
    ctrl.process_artisan_command(ArtisanCommand::SetHeater(50))
        .expect("manual takeover");
    assert_eq!(ctrl.get_state(), RoasterState::Preheating);
    assert!(!ctrl.get_status().pid_enabled, "manual mode after OT1");

    let t0 = Instant::from_millis(1_000_000);
    ctrl.status_mut().last_command_received_at_ms = t0.as_millis();
    ctrl.update_temperatures(25.0, 25.0, t0).unwrap();
    let _ = ctrl.update_control(t0);
    // Second tick so the heat-session clock sees the applied heater output.
    let t1 = Instant::from_millis(1_000_310);
    ctrl.status_mut().last_command_received_at_ms = t1.as_millis();
    ctrl.update_temperatures(25.5, 25.5, t1).unwrap();
    let _ = ctrl.update_control(t1);
    assert!(
        ctrl.get_status().ssr_output > 0.0,
        "test precondition: manual heater energized"
    );
    assert!(
        ctrl.heat_session_start.is_some(),
        "test precondition: the heat-session clock is armed"
    );

    // Tick at a timestamp implying ≥ 90 minutes of manual session time
    // (BT moves +2 °C across the gap so the probe-stuck detector stays
    // disarmed and only the time budget can trip).
    let t_far = Instant::from_millis(1_000_000 + 5_500_000);
    ctrl.status_mut().last_command_received_at_ms = t_far.as_millis();
    ctrl.update_temperatures(27.5, 27.5, t_far).unwrap();
    let r = ctrl.update_control(t_far);

    assert!(
        r.is_err(),
        "a manual session during Preheating must keep the manual budget"
    );
    assert!(
        ctrl.safety().is_emergency_active(),
        "MAX_MANUAL_HEAT_SESSION_SECS must latch a manual mid-preheat session"
    );
    assert_eq!(ctrl.get_state(), RoasterState::Error);
}

#[test]
fn pid_preheat_session_still_exempt_from_time_budget() {
    // Contrast for BUG 2: the exemption stays for a firmware-PID preheat
    // (the documented big-drum case). The tick is driven past BOTH caps
    // (1800 s roast, 5400 s manual) — if `pid_preheating` were wrongly
    // false the manual budget would latch here, so this test pins the
    // exemption at its boundary. Complements
    // `preheat_does_not_count_toward_max_roast_time` (P6).
    let mut ctrl = make_control();
    ctrl.process_artisan_command(ArtisanCommand::Preheat(200.0))
        .expect("preheat");
    assert!(ctrl.get_status().pid_enabled);

    let t0 = Instant::from_millis(1_000_000);
    ctrl.status_mut().last_command_received_at_ms = t0.as_millis();
    ctrl.update_temperatures(25.0, 25.0, t0).unwrap();
    let _ = ctrl.update_control(t0);
    let t1 = Instant::from_millis(1_000_310);
    ctrl.status_mut().last_command_received_at_ms = t1.as_millis();
    ctrl.update_temperatures(25.5, 25.5, t1).unwrap();
    let _ = ctrl.update_control(t1);
    assert!(
        ctrl.get_status().ssr_output > 0.0,
        "test precondition: PID preheat heater energized"
    );

    let t_far = Instant::from_millis(1_000_000 + 5_500_000); // +5500 s > BOTH caps
    ctrl.status_mut().last_command_received_at_ms = t_far.as_millis();
    ctrl.update_temperatures(27.5, 27.5, t_far).unwrap();
    let _ = ctrl.update_control(t_far);

    assert!(
        !ctrl.safety().is_emergency_active(),
        "a firmware-PID preheat must stay exempt from the time budgets"
    );
    assert_eq!(ctrl.get_state(), RoasterState::Preheating);
}

// ── H2: manual sessions get the 90-min cap, named roasts keep 30 min ──

#[test]
fn manual_session_does_not_trip_at_30min_but_trips_at_90() {
    // H2: a manual (OT1-driven, no START) session must survive a standard
    // drum preheat + roast (31 min here) and only trip at the 90-min
    // manual-session cap.
    use crate::config::constants::MAX_MANUAL_HEAT_SESSION_SECS;
    let mut ctrl = make_control();
    let _ = ctrl.process_artisan_command(ArtisanCommand::SetHeater(80));
    let _ = ctrl.process_artisan_command(ArtisanCommand::SetFan(40));

    let t0 = Instant::from_millis(6_000_000);
    ctrl.status_mut().last_command_received_at_ms = t0.as_millis();
    ctrl.update_temperatures(150.0, 200.0, t0).unwrap();
    let _ = ctrl.update_control(t0);
    let t1 = Instant::from_millis(6_000_310);
    ctrl.status_mut().last_command_received_at_ms = t1.as_millis();
    ctrl.update_temperatures(151.0, 200.0, t1).unwrap();
    let _ = ctrl.update_control(t1);
    assert!(
        ctrl.get_status().ssr_output > 0.0,
        "test precondition: manual heater must be energized"
    );
    assert!(ctrl.profile_start_time.is_none());

    // 31 min of manual heat — past the OLD 30-min trip, must survive now.
    ctrl.heat_session_start = Some(Instant::from_millis(t1.as_millis() - 31 * 60 * 1000));
    let t2 = Instant::from_millis(t1.as_millis() + 310);
    ctrl.status_mut().last_command_received_at_ms = t2.as_millis();
    ctrl.update_temperatures(152.0, 200.0, t2).unwrap();
    let _ = ctrl.update_control(t2);
    assert!(
        !ctrl.safety().is_emergency_active(),
        "H2: a 31-min manual session must NOT trip the 30-min roast budget"
    );

    // 91 min of manual heat — past the 90-min session cap, must trip.
    ctrl.heat_session_start = Some(Instant::from_millis(
        t2.as_millis() - (MAX_MANUAL_HEAT_SESSION_SECS as u64 + 60) * 1000,
    ));
    let t3 = Instant::from_millis(t2.as_millis() + 310);
    ctrl.status_mut().last_command_received_at_ms = t3.as_millis();
    ctrl.update_temperatures(153.0, 200.0, t3).unwrap();
    let _ = ctrl.update_control(t3);
    assert!(
        ctrl.safety().is_emergency_active(),
        "H2: a 91-min manual session must trip the manual-session cap"
    );
    assert_eq!(ctrl.get_state(), RoasterState::Error);
}

// ── H6: RoR guard follows firmware control, not roast state ──

#[test]
fn ror_guard_disarmed_after_start_then_manual_sliders() {
    // H6: START (as a "begin" button) then OT1 sliders — state stays
    // Heating with artisan_control=true, so the firmware-PID RoR guard
    // must stay disarmed: a 0.9 °C/s soft-band ramp must NOT trip.
    let mut ctrl = make_control();
    let _ = ctrl.process_artisan_command(ArtisanCommand::StartRoast);
    let _ = ctrl.process_artisan_command(ArtisanCommand::SetHeater(80));
    assert_eq!(ctrl.get_state(), RoasterState::Heating);
    assert!(ctrl.get_status().artisan_control);

    let t0 = Instant::from_millis(800_000);
    ctrl.status_mut().last_command_received_at_ms = t0.as_millis();
    ctrl.update_temperatures(100.0, 220.0, t0).unwrap();
    let _ = ctrl.update_control(t0);
    let mut bt = 100.0;
    let mut now = Instant::from_millis(800_310);
    for _ in 0..16 {
        bt += 0.28; // ~0.9 °C/s — inside the soft band
        ctrl.update_temperatures(bt, 220.0, now).unwrap();
        let _ = ctrl.update_control(now);
        now = Instant::from_millis(now.as_millis() + 310);
    }
    assert!(
        !ctrl.safety().is_emergency_active(),
        "H6: START+OT1 manual driving must keep the RoR guard disarmed"
    );
}

#[test]
fn ror_guard_armed_in_pure_firmware_pid() {
    // Control: the same ramp under pure firmware PID (START, no sliders)
    // keeps the guard armed and must trip on a sustained soft-band climb.
    let mut ctrl = make_control();
    let _ = ctrl.process_artisan_command(ArtisanCommand::StartRoast);
    assert!(!ctrl.get_status().artisan_control);

    let t0 = Instant::from_millis(900_000);
    ctrl.status_mut().last_command_received_at_ms = t0.as_millis();
    ctrl.update_temperatures(100.0, 220.0, t0).unwrap();
    let _ = ctrl.update_control(t0);
    let mut bt = 100.0;
    let mut now = Instant::from_millis(900_310);
    for _ in 0..24 {
        bt += 0.28; // ~0.9 °C/s — inside the soft band
        ctrl.update_temperatures(bt, 220.0, now).unwrap();
        let _ = ctrl.update_control(now);
        now = Instant::from_millis(now.as_millis() + 310);
    }
    assert!(
        ctrl.safety().is_emergency_active(),
        "H6-control: sustained soft-band climb in firmware PID must trip"
    );
}

// ── H8: hot manual equilibrium is not a stuck probe ──

#[test]
fn manual_hot_equilibrium_hold_does_not_latch_probe_stuck() {
    // H8: OT1 hold with BT flat at 180 °C next to ET 210 °C (thermal
    // equilibrium between batches) must NOT latch, even past 300 s.
    let mut ctrl = make_control();
    let _ = ctrl.process_artisan_command(ArtisanCommand::SetHeater(35));
    let _ = ctrl.process_artisan_command(ArtisanCommand::SetFan(40));

    let t0 = Instant::from_millis(1_000_000);
    ctrl.status_mut().last_command_received_at_ms = t0.as_millis();
    ctrl.update_temperatures(180.0, 210.0, t0).unwrap();
    let _ = ctrl.update_control(t0);

    let t1 = Instant::from_millis(
        1_000_000 + crate::config::constants::PROBE_STUCK_MANUAL_LATCH_SECS * 1000 + 1000,
    );
    ctrl.status_mut().last_command_received_at_ms = t1.as_millis();
    ctrl.update_temperatures(180.0, 210.0, t1).unwrap();
    let _ = ctrl.update_control(t1);

    assert!(
        !ctrl.safety().is_emergency_active(),
        "H8: a hot manual equilibrium hold must NOT latch probe-stuck"
    );
}

#[test]
fn manual_cold_flat_hold_still_latches_probe_stuck() {
    // The classic short signature (cold flat BT far from ET) still latches:
    // the H8 exemption only covers hot plausible holds.
    let mut ctrl = make_control();
    let _ = ctrl.process_artisan_command(ArtisanCommand::SetHeater(35));

    let t0 = Instant::from_millis(1_100_000);
    ctrl.status_mut().last_command_received_at_ms = t0.as_millis();
    ctrl.update_temperatures(25.0, 210.0, t0).unwrap();
    let _ = ctrl.update_control(t0);

    let t1 = Instant::from_millis(
        1_100_000 + crate::config::constants::PROBE_STUCK_MANUAL_LATCH_SECS * 1000 + 1000,
    );
    ctrl.status_mut().last_command_received_at_ms = t1.as_millis();
    ctrl.update_temperatures(25.0, 210.0, t1).unwrap();
    let _ = ctrl.update_control(t1);

    assert!(
        ctrl.safety().is_emergency_active(),
        "H8-control: a cold flat BT far from ET must still latch"
    );
}

// ── H3: a manual next batch reclaims the fan from the cooldown latch ──

#[test]
fn manual_batch_after_pid_off_keeps_operator_fan() {
    // H3: after PID;OFF, a manual next batch on a hot drum must follow the
    // commanded fan — not stay pinned at the cooldown 100 %.
    let mut ctrl = make_control();
    let _ = ctrl.process_artisan_command(ArtisanCommand::SetHeater(60));
    let _ = ctrl.process_artisan_command(ArtisanCommand::SetFan(40));
    let t0 = Instant::from_millis(3_000_000);
    ctrl.status_mut().last_command_received_at_ms = t0.as_millis();
    ctrl.update_temperatures(190.0, 200.0, t0).unwrap();
    let _ = ctrl.update_control(t0);

    let _ = ctrl.process_artisan_command(ArtisanCommand::Stop); // PID;OFF
                                                                // Next batch, drum still hot (BT > 60 °C).
    let _ = ctrl.process_artisan_command(ArtisanCommand::SetHeater(60));
    let _ = ctrl.process_artisan_command(ArtisanCommand::SetFan(40));
    let t1 = Instant::from_millis(3_030_000);
    ctrl.status_mut().last_command_received_at_ms = t1.as_millis();
    ctrl.update_temperatures(191.0, 200.0, t1).unwrap();
    let _ = ctrl.update_control(t1);

    let st = ctrl.get_status();
    assert_eq!(
        st.fan_output, 40.0,
        "H3: operator fan must win over the cooldown latch on a new batch"
    );
    assert!(st.ssr_output > 0.0);
}

#[test]
fn sliders_after_stop_then_pid_off_recovery_keep_operator_fan() {
    // H3b: STOP (wire EmergencyStop) → OT1 rejected → PID;OFF recovery →
    // sliders must drive the fan again.
    let mut ctrl = make_control();
    let _ = ctrl.process_artisan_command(ArtisanCommand::SetHeater(60));
    let _ = ctrl.process_artisan_command(ArtisanCommand::EmergencyStop);
    assert!(
        ctrl.process_artisan_command(ArtisanCommand::SetHeater(60))
            .is_err(),
        "OT1 while latched must be rejected"
    );
    let _ = ctrl.process_artisan_command(ArtisanCommand::Stop); // PID;OFF recovery
    let _ = ctrl.process_artisan_command(ArtisanCommand::SetHeater(60));
    let _ = ctrl.process_artisan_command(ArtisanCommand::SetFan(30));
    let t = Instant::from_millis(3_100_000);
    ctrl.status_mut().last_command_received_at_ms = t.as_millis();
    ctrl.update_temperatures(190.0, 200.0, t).unwrap();
    let _ = ctrl.update_control(t);

    assert_eq!(
        ctrl.get_status().fan_output,
        30.0,
        "H3b: operator fan must win after STOP → PID;OFF → sliders"
    );
}

// ── H12: START without a profile inherits the PREHEAT target ──

#[test]
fn start_without_profile_keeps_preheat_target() {
    // H12: PREHEAT 200 → START (no profile) must keep regulating 200 °C,
    // not jump to the 225 °C default.
    let mut ctrl = make_control();
    let _ = ctrl.process_artisan_command(ArtisanCommand::Preheat(200.0));
    assert_eq!(ctrl.get_status().target_temp, 200.0);

    let _ = ctrl.process_artisan_command(ArtisanCommand::StartRoast);
    assert_eq!(
        ctrl.get_status().target_temp,
        200.0,
        "H12: START without a profile must inherit the PREHEAT target"
    );
    assert_eq!(ctrl.get_state(), RoasterState::Heating);
}

#[test]
fn start_without_profile_or_preheat_uses_default_target() {
    // Without a preheat context the default still applies.
    let mut ctrl = make_control();
    let _ = ctrl.process_artisan_command(ArtisanCommand::StartRoast);
    assert_eq!(
        ctrl.get_status().target_temp,
        crate::config::constants::DEFAULT_TARGET_TEMP
    );
}

// ── H14: REG never clears or bypasses the latch ──

#[test]
fn run_regression_rejected_while_latched() {
    // BUG-2d-1 (audit 2026-10-16): the trigger is signaled inside
    // `handle_run_regression` (under the roaster mutex), so the command-path
    // latch gate is the ONLY thing that keeps `REG` from reaching the runner
    // while armed — it must reject before the handler body runs.
    let mut ctrl = make_control();
    let _ = ctrl.process_artisan_command(ArtisanCommand::EmergencyStop);
    assert!(ctrl.safety().is_emergency_active());

    let r = ctrl.process_artisan_command(ArtisanCommand::RunRegression);
    assert!(
        r.is_err(),
        "H14: REG while latched must be rejected, got {:?}",
        r
    );
    assert!(ctrl.safety().is_emergency_active());
}

// ── #CHARGE fires on a realistic 2.26 °C/s drop ──────

#[test]
fn charge_detection_fires_on_low_rate_drop() {
    // With CHARGE_DROP_THRESHOLD_C = 6.0, a ~2.26 °C/s drop (0.7 °C per
    // 310 ms tick) spanning the 10-sample deque (~3.1 s) fires #CHARGE — the
    // low end of the real 2–3 °C/s charge signature.
    let mut ctrl = make_control();
    let r = ctrl.process_artisan_command(ArtisanCommand::StartRoast);
    assert!(r.is_ok());
    assert_eq!(ctrl.get_state(), RoasterState::Heating);

    let t0 = Instant::from_millis(5_000);
    ctrl.update_temperatures(200.0, 220.0, t0).unwrap();
    let _ = ctrl.update_control(t0);
    let mut bt = 199.3;
    let mut now = Instant::from_millis(5_310);
    for _ in 1..10 {
        ctrl.update_temperatures(bt, 220.0, now).unwrap();
        let _ = ctrl.update_control(now);
        bt -= 0.7;
        now = Instant::from_millis(now.as_millis() + 310);
    }
    assert!(
        ctrl.get_status().charge_detected,
        "P10: a ~2.26 °C/s drop must fire #CHARGE with the 6.0 °C threshold"
    );
}

// ── START resets the charge-detection state ──────────

#[test]
fn start_clears_charge_state() {
    // A batch that ends WITHOUT a STOP (e.g. PREHEAT → START cadence) must
    // not keep `charge_detected` latched; otherwise the `!charge_detected`
    // gate never re-fires #CHARGE on the next batch. START resets it
    // (idempotent with the `stop_streaming` reset on STOP/OFF).
    let mut ctrl = make_control();
    // Simulate a previous roast in which charge was detected.
    ctrl.batch.charge_detected = true;
    ctrl.batch.charge_time = Some(Instant::from_millis(100));
    ctrl.status_mut().charge_detected = true;

    let r = ctrl.process_artisan_command(ArtisanCommand::StartRoast);
    assert!(r.is_ok());
    assert_eq!(ctrl.get_state(), RoasterState::Heating);
    assert!(
        !ctrl.batch.charge_detected
            && ctrl.batch.charge_time.is_none()
            && !ctrl.get_status().charge_detected,
        "P11: START must clear the charge-detection state for the next batch"
    );
}

// ── Fan retry discipline in emergency paths ────

/// Shared per-instance attempt counter for `FlakyFan` (an `Arc` so the
/// test can read the count after the fan is moved into the control
/// object; a `critical_section::Mutex` keeps the fan `Send` as required
/// by `Box<dyn Fan + Send>`). Each test owns its own `Arc`, so tests
/// running in parallel never interfere.
type FanAttemptCounter = Arc<Mutex<RefCell<u8>>>;

fn new_fan_attempt_counter() -> FanAttemptCounter {
    Arc::new(Mutex::new(RefCell::new(0)))
}

fn read_fan_attempts(counter: &FanAttemptCounter) -> u8 {
    critical_section::with(|cs| *counter.borrow(cs).borrow())
}

/// Fan stub whose `emergency_set_speed` fails for the first `fail_attempts`
/// calls, then succeeds. Used to verify that the emergency paths retry the
/// fan instead of giving up after one attempt and that `status.fan_output`
/// is only published after a successful write.
struct FlakyFan {
    fail_attempts: u8,
    attempts: FanAttemptCounter,
    last_speed: RefCell<f32>,
}

impl FlakyFan {
    fn new(fail_attempts: u8, attempts: FanAttemptCounter) -> Self {
        Self {
            fail_attempts,
            attempts,
            last_speed: RefCell::new(0.0),
        }
    }
}

impl Fan for FlakyFan {
    fn set_speed(&mut self, duty: f32) -> Result<(), RoasterError> {
        *self.last_speed.borrow_mut() = duty;
        Ok(())
    }

    fn emergency_set_speed(&mut self, percentage: f32) -> Result<(), RoasterError> {
        let attempt = critical_section::with(|cs| {
            let mut n = self.attempts.borrow(cs).borrow_mut();
            *n = n.saturating_add(1);
            *n
        });
        if attempt <= self.fail_attempts {
            return Err(RoasterError::HardwareError {
                source: Some("flaky_fan"),
            });
        }
        *self.last_speed.borrow_mut() = percentage;
        Ok(())
    }

    fn get_speed(&self) -> f32 {
        *self.last_speed.borrow()
    }
}

fn make_control_with_fan(fan: Box<dyn Fan + Send>) -> RoasterControl {
    let heater = Box::new(StubHeater::new());
    RoasterControl::new(heater, fan, SensorConversionHub::new()).expect("test control should build")
}

#[test]
fn emergency_shutdown_fan_retries_until_success() {
    // A fan that fails twice and then succeeds must still end at 100 %: the
    // fan gets EMERGENCY_HEATER_OFF_RETRIES-style retries.
    let attempts = new_fan_attempt_counter();
    let fan = Box::new(FlakyFan::new(2, attempts.clone()));
    let mut ctrl = make_control_with_fan(fan);

    let result = ctrl.emergency_shutdown("test");
    assert!(matches!(
        result,
        Err(RoasterError::EmergencyShutdown { .. })
    ));
    assert_eq!(ctrl.get_state(), RoasterState::Error);
    assert_eq!(
        read_fan_attempts(&attempts),
        crate::config::constants::EMERGENCY_FAN_RETRIES,
        "B-L: the fan must be retried EMERGENCY_FAN_RETRIES times"
    );
    assert!(
        ctrl.get_status().fan_output == 100.0,
        "B-L: fan retries must land at 100 % (fan_output = {})",
        ctrl.get_status().fan_output
    );
}

#[test]
fn emergency_shutdown_fan_total_failure_keeps_fan_output_honest() {
    // When the fan never accepts a write, `status.fan_output` must NOT claim
    // 100 %. A total fan failure during an internal trap escalates as
    // `HardwareError(emergency_fan_failed)` so the control loop surfaces an
    // ERR to Artisan ("no fan means unsafe to continue").
    let attempts = new_fan_attempt_counter();
    let fan = Box::new(FlakyFan::new(u8::MAX, attempts.clone()));
    let mut ctrl = make_control_with_fan(fan);

    let result = ctrl.emergency_shutdown("test");
    assert!(
            matches!(
                result,
                Err(RoasterError::HardwareError {
                    source: Some("emergency_fan_failed")
                })
            ),
            "S4: a total fan failure must escalate as HardwareError(emergency_fan_failed), got {result:?}"
        );
    assert_eq!(ctrl.get_state(), RoasterState::Error);
    assert_eq!(
        read_fan_attempts(&attempts),
        crate::config::constants::EMERGENCY_FAN_RETRIES,
        "B-L: the fan gets exactly EMERGENCY_FAN_RETRIES attempts before giving up"
    );
    assert_ne!(
        ctrl.get_status().fan_output,
        100.0,
        "B-L: fan_output must reflect the physical state (fan never reached 100 %)"
    );
}

#[test]
fn artisan_stop_fan_failure_returns_err() {
    // The Artisan STOP token path (`handle_emergency_stop`) escalates when
    // the fan cannot reach 100 % — the control loop then emits an ERR to
    // Artisan instead of silently acknowledging.
    let attempts = new_fan_attempt_counter();
    let fan = Box::new(FlakyFan::new(u8::MAX, attempts.clone()));
    let mut ctrl = make_control_with_fan(fan);

    let result = ctrl.process_artisan_command(ArtisanCommand::EmergencyStop);
    assert!(result.is_err(), "B-H: fan failure must propagate as Err");
    assert!(ctrl.safety().is_emergency_active());
    assert_eq!(ctrl.get_state(), RoasterState::Error);
    assert_ne!(
        ctrl.get_status().fan_output,
        100.0,
        "B-H: fan_output must not claim 100 % when the fan never moved"
    );
}

#[test]
fn artisan_stop_fan_success_returns_ok() {
    // With a working fan the STOP path acknowledges.
    let fan = Box::new(StubFan::new());
    let mut ctrl = make_control_with_fan(fan);

    let result = ctrl.process_artisan_command(ArtisanCommand::EmergencyStop);
    assert!(result.is_ok());
    assert!(ctrl.safety().is_emergency_active());
    assert_eq!(ctrl.get_state(), RoasterState::Error);
    assert_eq!(
        ctrl.get_status().fan_output,
        100.0,
        "B-H: successful fan write must publish 100 %"
    );
}

// ── AUDIT 2026-09-25 (BUG 3): honest `ssr_output` when the heater-off
// write fails on a STOP path ────────────────────────────────────────────────

/// Heater stub that accepts every energizing write but REFUSES every
/// off-write (`set_power(0.0)` fails, all retries) — simulates an SSR whose
/// physical state is stuck ON / unknown. The `Heater` trait needs no shared
/// counter here: the failure condition is the duty value itself.
struct StuckOnHeater;

impl Heater for StuckOnHeater {
    fn set_power(&mut self, duty: f32) -> Result<(), RoasterError> {
        if duty <= 0.0 {
            Err(RoasterError::HardwareError {
                source: Some("test_heater_stuck_on"),
            })
        } else {
            Ok(())
        }
    }

    fn get_status(&self) -> SsrHardwareStatus {
        SsrHardwareStatus::Available
    }
}

fn make_control_with_heater(heater: Box<dyn Heater + Send>) -> RoasterControl {
    let fan = Box::new(StubFan::new());
    RoasterControl::new(heater, fan, SensorConversionHub::new()).expect("test control should build")
}

/// Energize the heater and return the duty the SSR latched.
fn energize_and_duty(ctrl: &mut RoasterControl) -> f32 {
    ctrl.process_artisan_command(ArtisanCommand::SetHeater(60))
        .expect("energize write must succeed");
    let duty = ctrl.get_status().ssr_output;
    assert!(duty > 0.0, "test precondition: heater energized");
    duty
}

#[test]
fn internal_trap_keeps_honest_duty_when_heater_off_fails() {
    // Control case pinning the EXISTING contract: the internal trap
    // (`emergency_shutdown`) deliberately keeps the last duty on the wire
    // when the off-write fails — `ssr_hardware_status = Error` is the
    // honest signal (see `ActuatorController::emergency_shutdown`).
    let mut ctrl = make_control_with_heater(Box::new(StuckOnHeater));
    let duty = energize_and_duty(&mut ctrl);

    let _ = ctrl.emergency_shutdown("test internal trap");
    let s = ctrl.get_status();
    assert_eq!(s.ssr_hardware_status, SsrHardwareStatus::Error);
    assert_eq!(
        s.ssr_output, duty,
        "internal trap must keep the honest duty on a failed off-write"
    );
}

#[test]
fn emergency_stop_keeps_honest_duty_when_heater_off_fails() {
    // BUG 3: with every off-write failing, the operator STOP path must NOT
    // publish `ssr_output = 0.0` — the heater's last duty is physical truth
    // and the supervision gates (comms-idle / MAX_ROAST_TIME) key on a
    // non-zero duty. The STOP path must match the internal-trap contract.
    let mut ctrl = make_control_with_heater(Box::new(StuckOnHeater));
    let duty = energize_and_duty(&mut ctrl);

    ctrl.process_artisan_command(ArtisanCommand::EmergencyStop)
        .expect("STOP is Ok when the fan reaches 100 %");
    let s = ctrl.get_status();
    assert_eq!(s.ssr_hardware_status, SsrHardwareStatus::Error);
    assert_eq!(
        s.ssr_output, duty,
        "STOP must keep the honest duty on a failed off-write (not 0.0)"
    );

    // The next control tick escalates: the cleared manual state forces a
    // 0 % write, which fails the same way → "Heater control failure"
    // emergency latches, still with the honest duty preserved.
    let t0 = Instant::from_millis(50_000);
    ctrl.status_mut().last_command_received_at_ms = t0.as_millis();
    ctrl.update_temperatures(30.0, 30.0, t0).unwrap();
    let r = ctrl.update_control(t0);
    assert!(r.is_err(), "the failed 0 % write must escalate");
    assert!(ctrl.safety().is_emergency_active());
    assert_eq!(
        ctrl.get_status().ssr_output,
        duty,
        "the escalation latch must keep the honest duty"
    );
}

#[test]
fn pid_off_keeps_honest_duty_when_heater_off_fails() {
    // BUG 3, PID;OFF path: `ArtisanCommand::Stop` → `handle_stop` →
    // `stop_streaming` must publish 0 % ONLY after a successful off-write.
    // With the stuck heater the duty stays honest; the following tick
    // escalates to the "Heater control failure" emergency.
    let mut ctrl = make_control_with_heater(Box::new(StuckOnHeater));
    let duty = energize_and_duty(&mut ctrl);

    ctrl.process_artisan_command(ArtisanCommand::Stop)
        .expect("PID;OFF is Ok when the fan write succeeds");
    assert_eq!(
        ctrl.get_status().ssr_output,
        duty,
        "PID;OFF must keep the honest duty on a failed off-write"
    );

    let t0 = Instant::from_millis(50_000);
    ctrl.status_mut().last_command_received_at_ms = t0.as_millis();
    ctrl.update_temperatures(30.0, 30.0, t0).unwrap();
    let r = ctrl.update_control(t0);
    assert!(r.is_err(), "the failed 0 % write must escalate");
    assert!(ctrl.safety().is_emergency_active());
    assert_eq!(ctrl.get_status().ssr_output, duty, "duty stays honest");
}

#[test]
fn stop_paths_zero_duty_when_heater_off_succeeds() {
    // Control case: with a healthy heater every STOP path still publishes
    // 0 % (the zero moved from `dispatch.stop_streaming` to the callers —
    // the success path must be byte-identical with the old behaviour).
    let mut ctrl = make_control();
    let duty = energize_and_duty(&mut ctrl);
    assert!(duty > 0.0);

    // PID;OFF (Stop → handle_stop → stop_streaming)
    ctrl.process_artisan_command(ArtisanCommand::Stop)
        .expect("PID;OFF succeeds with a healthy heater");
    assert_eq!(
        ctrl.get_status().ssr_output,
        0.0,
        "successful off-write must publish 0 %"
    );

    // EmergencyStop (STOP → handle_emergency_stop)
    let mut ctrl2 = make_control();
    energize_and_duty(&mut ctrl2);
    ctrl2
        .process_artisan_command(ArtisanCommand::EmergencyStop)
        .expect("STOP succeeds with a healthy heater");
    assert_eq!(
        ctrl2.get_status().ssr_output,
        0.0,
        "successful off-write must publish 0 %"
    );
}

// ── R0: guard_arming table ──

#[test]
fn guard_arming_table_idle_manual() {
    // Idle + OT1 60, 1 tick: manual heat session.
    let mut ctrl = make_control();
    let _ = ctrl.process_artisan_command(ArtisanCommand::SetHeater(60));
    let t0 = Instant::now();
    ctrl.status_mut().last_command_received_at_ms = t0.as_millis();
    ctrl.update_temperatures(150.0, 180.0, t0).unwrap();
    let _ = ctrl.update_control(t0);
    let heater_energized = ctrl.get_status().ssr_output > 0.0;
    assert!(heater_energized);
    let pv = ctrl.get_status().bean_temp;
    let arming = ctrl.guard_arming(heater_energized, pv);
    assert!(arming.comms_idle);
    let (anchor, limit) = arming
        .time_budget
        .expect("manual session must arm time budget");
    assert_eq!(
        limit,
        crate::config::constants::MAX_MANUAL_HEAT_SESSION_SECS
    );
    assert_eq!(Some(anchor), ctrl.heat_session_start);
    assert!(!arming.ror);
    // R2: BT 150 hot with ET 180 flat since the anchor → equilibrium exempt,
    // but the detector stays armed (it re-anchors the clock instead).
    assert!(arming.probe_stuck_mode);
    assert!(arming.probe_stuck_equilibrium_exempt);
}

#[test]
fn guard_arming_table_heating_fw_pid() {
    // Heating after START (firmware PID in control).
    let mut ctrl = make_control();
    let _ = ctrl.process_artisan_command(ArtisanCommand::StartRoast);
    let t0 = Instant::now();
    ctrl.status_mut().last_command_received_at_ms = t0.as_millis();
    ctrl.update_temperatures(180.0, 220.0, t0).unwrap();
    let _ = ctrl.update_control(t0);
    let heater_energized = ctrl.get_status().ssr_output > 0.0;
    let pv = ctrl.get_status().bean_temp;
    let arming = ctrl.guard_arming(heater_energized, pv);
    assert!(arming.comms_idle);
    assert!(arming.ror, "Heating under FW-PID must arm RoR");
    let (_, limit) = arming.time_budget.expect("Heating must arm time budget");
    assert_eq!(limit, crate::config::constants::MAX_ROAST_TIME_SECS);
}

#[test]
fn guard_arming_table_preheat_pid_exempt() {
    // PREHEAT under firmware PID with heater on: exempt from time budget, RoR off.
    let mut ctrl = make_control();
    let _ = ctrl.process_artisan_command(ArtisanCommand::Preheat(200.0));
    let t0 = Instant::now();
    ctrl.status_mut().last_command_received_at_ms = t0.as_millis();
    ctrl.update_temperatures(150.0, 170.0, t0).unwrap();
    let _ = ctrl.update_control(t0);
    let heater_energized = ctrl.get_status().ssr_output > 0.0;
    assert!(heater_energized, "PREHEAT must energize heater");
    let pv = ctrl.get_status().bean_temp;
    let arming = ctrl.guard_arming(heater_energized, pv);
    assert!(arming.comms_idle);
    assert!(
        arming.time_budget.is_none(),
        "PID preheating must be exempt from the time cap"
    );
    assert!(!arming.ror);
}

#[test]
fn guard_arming_table_preheat_manual_takeover_keeps_budget() {
    // BUG 2: PREHEAT + OT1 takeover stays a manual session with the 90 min cap.
    let mut ctrl = make_control();
    let _ = ctrl.process_artisan_command(ArtisanCommand::Preheat(200.0));
    let _ = ctrl.process_artisan_command(ArtisanCommand::SetHeater(50));
    let t0 = Instant::now();
    ctrl.status_mut().last_command_received_at_ms = t0.as_millis();
    ctrl.update_temperatures(150.0, 170.0, t0).unwrap();
    let _ = ctrl.update_control(t0);
    let heater_energized = ctrl.get_status().ssr_output > 0.0;
    assert!(heater_energized);
    let pv = ctrl.get_status().bean_temp;
    let arming = ctrl.guard_arming(heater_energized, pv);
    let (_, limit) = arming
        .time_budget
        .expect("manual takeover mid-preheat must keep the manual budget");
    assert_eq!(
        limit,
        crate::config::constants::MAX_MANUAL_HEAT_SESSION_SECS
    );
}

#[test]
fn guard_arming_table_idle_no_heat_all_off() {
    let ctrl = make_control();
    let arming = ctrl.guard_arming(false, 25.0);
    assert!(!arming.comms_idle);
    assert!(arming.time_budget.is_none());
    assert!(!arming.ror);
}

// ── T1 (audit 2026-12-09): PID;SV only records the setpoint when PID is off ──

#[test]
fn t1_pid_sv_while_idle_only_stores_setpoint() {
    let mut ctrl = make_control();
    ctrl.process_artisan_command(ArtisanCommand::SetTargetTemp(200.0))
        .expect("PID;SV");
    let st = ctrl.get_status();
    assert!(!st.pid_enabled, "PID;SV while idle must NOT enable the PID");
    assert_eq!(ctrl.get_state(), RoasterState::Idle);
    assert_eq!(st.target_temp, 200.0);
}

#[test]
fn t1_pid_sv_in_manual_mode_stays_manual() {
    let mut ctrl = make_control();
    ctrl.process_artisan_command(ArtisanCommand::SetHeater(30))
        .expect("OT1 30");
    ctrl.process_artisan_command(ArtisanCommand::SetTargetTemp(200.0))
        .expect("PID;SV");
    let st = ctrl.get_status();
    assert!(!st.pid_enabled, "PID;SV must not switch manual → PID");
    assert!(st.artisan_control, "manual mode must be kept");
}

#[test]
fn t1_pid_on_after_sv_uses_stored_setpoint() {
    let mut ctrl = make_control();
    ctrl.process_artisan_command(ArtisanCommand::SetTargetTemp(200.0))
        .expect("PID;SV");
    ctrl.process_artisan_command(ArtisanCommand::PidOn)
        .expect("PID;ON");
    let st = ctrl.get_status();
    assert!(st.pid_enabled);
    assert_eq!(
        st.target_temp, 200.0,
        "PID;ON must start from the stored SV"
    );
}

#[test]
fn t1_pid_sv_while_pid_on_moves_setpoint() {
    let mut ctrl = make_control();
    ctrl.process_artisan_command(ArtisanCommand::PidOn)
        .expect("PID;ON");
    ctrl.process_artisan_command(ArtisanCommand::SetTargetTemp(210.0))
        .expect("PID;SV");
    assert!(ctrl.get_status().pid_enabled);
    assert_eq!(ctrl.get_status().target_temp, 210.0);
}
