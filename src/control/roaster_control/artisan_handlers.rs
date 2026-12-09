//! Artisan wire-command gate and per-command handlers for
//! [`RoasterControl`](super::RoasterControl).
//!
//! P2-7 (audit 2026-12): extracted from `roaster_control.rs` so the facade
//! file keeps the control-loop tick, the safety latches and the PID/manual
//! machinery, while everything about how a parsed wire command is gated and
//! dispatched lives here. The split is a pure code move — no logic changed:
//!
//! - `process_artisan_command_at` applies the safety-latch whitelist
//!   (docs/PROTOCOL.md §11) and dispatches every `ArtisanCommand` variant to
//!   its handler;
//! - one `handle_*` method per command family: charge/drop markers, SIM plant
//!   control, RoR-profile load/unload, TUNE, roast-session start, manual
//!   actuators, monitoring, PID/profile configuration and `#DUMP`.
//!
//! This is a second `impl RoasterControl` block: the methods are private to
//! this module, and the rest of the crate reaches them only through the `pub`
//! dispatch entry points. The machinery the handlers use (manual-policy
//! forwarding, tune state, RoR-follow, PID re-arm, notification senders)
//! stays in the facade and is reachable from here because child modules can
//! see the parent's private items.
//!
//! The executable spec behind the latch whitelist is
//! `tests/latch_whitelist_matrix.rs`.

use embassy_time::Instant;
use log::{debug, error, info, warn};

use super::RoasterControl;
use super::RoasterError;
use crate::config::*;

impl RoasterControl {
    /// CORE-0: `process_artisan_command` with the command-clock instant passed
    /// in. Every time stamp a command handler takes comes from `now`, so a
    /// host test running on synthetic time is fully deterministic.
    pub fn process_artisan_command_at(
        &mut self,
        command: crate::config::ArtisanCommand,
        now: Instant,
    ) -> Result<(), RoasterError> {
        // Record wall-clock (millis-since-boot) of last command for idle timeout.
        self.status.last_command_received_at_ms = now.as_millis();

        // DIFF E4: any operator command except monitoring/handshake (and
        // TUNE;STATUS) aborts a running step test — the operator took over.
        if (self.autotune.is_some() || self.pending_tune.is_some())
            && !matches!(
                command,
                crate::config::ArtisanCommand::ReadStatus
                    | crate::config::ArtisanCommand::StatusReport
                    | crate::config::ArtisanCommand::Chan(_)
                    | crate::config::ArtisanCommand::Units(_)
                    | crate::config::ArtisanCommand::Filt(_)
                    | crate::config::ArtisanCommand::SetStreaming(_)
                    | crate::config::ArtisanCommand::Sim(crate::config::SimCommand::Status)
                    | crate::config::ArtisanCommand::Tune(crate::config::TuneCommand::Status)
            )
        {
            self.abort_tune();
        }

        // Reject all commands when a fault condition is active. Prevents
        // heater ramp commands from worsening an over-temp situation detected
        // between sensor reads.
        // Exception: READ, STATUS, STOP, EmergencyStop and the handshake
        // commands CHAN/UNITS/FILT are always allowed.
        // READ/STATUS are monitoring; STOP/EmergencyStop are safety; and
        // START/PREHEAT are deliberately NOT whitelisted: they must not
        // re-energize until the operator recovers with `PID;OFF`, so a serial
        // client cannot defeat a latched over-temp or a stuck SSR by sending
        // START + OT1.
        // CHAN/UNITS/FILT are pure handshake/display-state commands with no
        // actuator or latch side effects (handle_chan records the request code +
        // acks; handle_filt records the requested filter + acks; handle_units
        // only switches the display scale). Rejecting them would break
        // Artisan reconnects: the ArduinoTC4 driver hard-fails its
        // initialisation ("Arduino could not set channels/units/filters") on
        // any non-'#' line and re-initialises forever, so a latched device
        // could never be re-attached. Allowing them keeps the handshake
        // working while the latch still rejects every re-energizing command
        // below.
        if self.status.fault_condition {
            match command {
                crate::config::ArtisanCommand::ReadStatus
                | crate::config::ArtisanCommand::StatusReport
                | crate::config::ArtisanCommand::Stop
                | crate::config::ArtisanCommand::EmergencyStop
                | crate::config::ArtisanCommand::Chan(_)
                | crate::config::ArtisanCommand::Units(_)
                | crate::config::ArtisanCommand::Filt(_)
                | crate::config::ArtisanCommand::SetStreaming(_)
                // DIFF E1: pure markers, no actuator side effect — never ERR.
                | crate::config::ArtisanCommand::Charge(_)
                | crate::config::ArtisanCommand::Drop
                // P-9 (audit 2026-10-06): report / unload only, no actuator effect.
                | crate::config::ArtisanCommand::Tune(crate::config::TuneCommand::Status)
                | crate::config::ArtisanCommand::ClearRorProfile
                // SIM;STATUS is monitoring only, like READ/STATUS.
                | crate::config::ArtisanCommand::Sim(crate::config::SimCommand::Status) => { /* allow */ }
                _ => {
                    warn!("Command rejected: fault condition active");
                    // BUG-2c-1/BUG-2c-2 (audits 2026-10-04, 2026-10-16): a
                    // refused PROFILE/FANPROFILE/RORPROFILE must take its
                    // staged payload with it (parse-time staging), but ONLY
                    // its own — the matching FIFO's OLDEST entry, since
                    // commands are processed in order. A wipe-all would also
                    // erase an earlier accepted command's payload the control
                    // loop has not consumed yet.
                    crate::input::parser::discard_oldest_staged_profile(&command);
                    return Err(RoasterError::InvalidState {
                        source: Some("fault_condition_active"),
                    });
                }
            }
        }

        let current_time = now;

        match command {
            crate::config::ArtisanCommand::StartRoast => self.handle_start_roast(current_time),
            // H11: `PID;ON` enables firmware PID but is NOT in the latch
            // whitelist above — while `fault_condition` holds it is rejected
            // with `fault_condition_active` instead of clearing the latch.
            crate::config::ArtisanCommand::PidOn => self.handle_pid_on(current_time),
            crate::config::ArtisanCommand::SetHeater(value) => {
                self.handle_set_heater(value, current_time)
            }
            crate::config::ArtisanCommand::SetFan(value) => {
                self.handle_set_fan(value, current_time)
            }
            crate::config::ArtisanCommand::SetFanSpeed(value, was_clamped) => {
                self.handle_set_fan_speed(value, was_clamped, current_time)
            }
            crate::config::ArtisanCommand::Stop => {
                // `STOP` on the wire parses to `EmergencyStop` and arms the
                // emergency latch, and the internal
                // `RoasterCommand::StopRoast → clear_emergency_explicit` path
                // has no protocol producer. There is no bare `OFF` on the
                // wire — the recovery command is `PID;OFF` (or `PID,OFF`),
                // which parses to `ArtisanCommand::Stop`. Make it the
                // *unconditional* recovery: if any fault or emergency latch is
                // active, clear it BEFORE running the normal stop, so the host
                // always has a reachable door back to `Idle`. The whitelist at
                // the top of this method already permits `Stop` while
                // `fault_condition` is active.
                if self.status.fault_condition || self.safety.is_emergency_active() {
                    self.clear_emergency_explicit();
                }
                self.handle_stop()
            }
            crate::config::ArtisanCommand::EmergencyStop => self.handle_emergency_stop(),
            crate::config::ArtisanCommand::IncreaseHeater => {
                self.handle_increase_heater(current_time)
            }
            crate::config::ArtisanCommand::DecreaseHeater => {
                self.handle_decrease_heater(current_time)
            }
            crate::config::ArtisanCommand::StatusReport => self.handle_status_report(),
            crate::config::ArtisanCommand::ReadStatus => self.handle_read_status(),
            crate::config::ArtisanCommand::Chan(rate) => self.handle_chan(rate),
            crate::config::ArtisanCommand::RunRegression => self.handle_run_regression(),
            crate::config::ArtisanCommand::Units(is_fahrenheit) => {
                self.handle_units(is_fahrenheit, current_time)
            }
            crate::config::ArtisanCommand::Filt(val) => self.handle_filt(val),
            crate::config::ArtisanCommand::SetPidGain(kp, ki, kd) => {
                self.handle_set_pid_gain(kp, ki, kd)
            }
            crate::config::ArtisanCommand::SetTargetTemp(target) => {
                self.handle_set_target_temp(target)
            }
            crate::config::ArtisanCommand::SetProfile => self.handle_set_profile(),
            crate::config::ArtisanCommand::DumpLog => self.handle_dump_log(),
            crate::config::ArtisanCommand::Preheat(target) => self.handle_preheat(target),
            crate::config::ArtisanCommand::SetFanProfile => self.handle_set_fan_profile(),
            crate::config::ArtisanCommand::SetPidChannel(ch) => self.handle_set_pid_channel(ch),
            crate::config::ArtisanCommand::SetPidCycleTime(ms) => {
                self.handle_set_pid_cycle_time(ms)
            }
            crate::config::ArtisanCommand::SetPidOutputLimits(min, max) => {
                self.handle_set_pid_output_limits(min, max)
            }
            crate::config::ArtisanCommand::SetStreaming(enabled) => {
                self.handle_set_streaming(enabled)
            }
            crate::config::ArtisanCommand::Charge(grams) => self.handle_charge(grams),
            crate::config::ArtisanCommand::Drop => self.handle_drop(),
            crate::config::ArtisanCommand::SetRorProfile => self.handle_set_ror_profile(),
            crate::config::ArtisanCommand::ClearRorProfile => self.handle_clear_ror_profile(),
            crate::config::ArtisanCommand::Tune(cmd) => self.handle_tune(cmd),
            crate::config::ArtisanCommand::Sim(cmd) => self.handle_sim(cmd),
        }
    }

    /// DIFF E1: `CHARGE` marker. Only records the request; the anchor is set
    /// on the next control tick by `apply_pending_charge`.
    fn handle_charge(&mut self, grams: Option<u16>) -> Result<(), RoasterError> {
        self.batch.on_charge_command(grams, self.status.bean_temp);
        info!("Artisan+ CHARGE marker received (batch {:?} g)", grams);
        Ok(())
    }

    /// DIFF E1: `DROP` marker. Never touches heater or fan.
    fn handle_drop(&mut self) -> Result<(), RoasterError> {
        let roast_active = matches!(self.state, RoasterState::Heating | RoasterState::Stable);
        self.batch.on_drop(roast_active);
        if roast_active {
            self.status.charge_detected = false;
        }
        info!("Artisan+ DROP marker received");
        Ok(())
    }

    /// `SIM;...` commands: drive the synthetic source for hardware-in-the-loop
    /// scenarios. Compiles to an `ERR sim_unavailable` acknowledgement when
    /// the firmware was built without `simulated-sensors`.
    #[cfg(feature = "simulated-sensors")]
    fn handle_sim(&mut self, command: SimCommand) -> Result<(), RoasterError> {
        use crate::logging::traceability::TRACE_EVENT_MAX_LEN;
        use core::fmt::Write as _;

        match command {
            SimCommand::Status => {
                let snap = self.sensor.simulation_snapshot();
                let mut msg = heapless::String::<TRACE_EVENT_MAX_LEN>::new();
                let _ = write!(
                    msg,
                    "#SIM;PLANT;bt={:.1};et={:.1};heater={:.1};fan={:.1};plant={};frozen={};bfault=0x{:02X};efault=0x{:02X}\r\n",
                    snap.bean_temp,
                    snap.env_temp,
                    snap.heater_pct,
                    snap.fan_pct,
                    u8::from(snap.has_plant),
                    u8::from(snap.frozen),
                    snap.bean_fault,
                    snap.env_fault,
                );
                self.send_text_response(&msg);
            }
            SimCommand::Reset => {
                if !matches!(self.state, RoasterState::Idle) {
                    return Err(RoasterError::InvalidState {
                        source: Some("sim_reset_requires_idle"),
                    });
                }
                self.sensor.reset_simulation();
                self.send_text_response("OK sim_reset\r\n");
            }
            SimCommand::Fault { bean, env } => {
                self.sensor.set_simulated_faults(bean, env);
                self.send_text_response("OK sim_fault\r\n");
            }
            SimCommand::Charge(drop_c) => {
                if !self.sensor.simulation_snapshot().has_plant {
                    self.send_text_response("ERR sim_no_plant\r\n");
                    return Ok(());
                }
                self.sensor.inject_simulated_charge(drop_c);
                self.send_text_response("OK sim_charge\r\n");
            }
            SimCommand::Temp { bean, env } => {
                self.sensor
                    .set_simulated_temperature_override(Some((bean, env)));
                self.send_text_response("OK sim_temp\r\n");
            }
            SimCommand::ClearTemp => {
                self.sensor.set_simulated_temperature_override(None);
                self.send_text_response("OK sim_temp_cleared\r\n");
            }
            SimCommand::Freeze(frozen) => {
                self.sensor.set_simulated_frozen(frozen);
                self.send_text_response(if frozen {
                    "OK sim_frozen\r\n"
                } else {
                    "OK sim_unfrozen\r\n"
                });
            }
        }
        Ok(())
    }

    #[cfg(not(feature = "simulated-sensors"))]
    fn handle_sim(&mut self, _command: SimCommand) -> Result<(), RoasterError> {
        self.send_text_response("ERR sim_unavailable\r\n");
        Ok(())
    }

    /// DIFF E3: `RORPROFILE;...` — convert °F/min to °C/min, validate, store.
    fn handle_set_ror_profile(&mut self) -> Result<(), RoasterError> {
        let Some(mut profile) = crate::input::parser::ror_profile_take() else {
            warn!("SetRorProfile received but no RoR profile staged");
            return Ok(());
        };
        if self.status.temperature_settings.is_fahrenheit() {
            for p in profile.points.iter_mut() {
                p.ror_c_per_min /= 1.8;
            }
        }
        if let Err(reason) = profile.validate() {
            warn!("RORPROFILE rejected: {}", reason);
            return Err(RoasterError::InvalidState {
                source: Some(reason),
            });
        }
        info!("RoR profile loaded: {} points", profile.points.len());
        self.ror_profile = Some(profile);
        Ok(())
    }

    /// DIFF E3: `RORPROFILE;OFF`.
    fn handle_clear_ror_profile(&mut self) -> Result<(), RoasterError> {
        self.ror_profile = None;
        self.stop_ror_follow();
        info!("RoR profile cleared");
        Ok(())
    }

    /// DIFF E4: `TUNE;...` handler. `Start` only queues the request; the
    /// test itself starts on the next control tick (`advance_tune`).
    fn handle_tune(&mut self, cmd: crate::config::TuneCommand) -> Result<(), RoasterError> {
        use crate::config::TuneCommand;
        match cmd {
            TuneCommand::Start(step) => {
                if !self.control_mode().operator_manual() {
                    return Err(RoasterError::InvalidState {
                        source: Some("tune_needs_manual_mode"),
                    });
                }
                if self.status.pid_channel == 1 {
                    // M-6 (audit 2026-10-06): the step test identifies the BT
                    // plant; its gains must not drive an ET (PID;CHAN;1) loop.
                    return Err(RoasterError::InvalidState {
                        source: Some("tune_needs_bt_channel"),
                    });
                }
                if self.cooling_active {
                    return Err(RoasterError::InvalidState {
                        source: Some("tune_cooling_active"),
                    });
                }
                self.pending_tune = Some(step);
                info!("TUNE requested: step {}%", step);
                Ok(())
            }
            TuneCommand::Abort => {
                self.abort_tune();
                Ok(())
            }
            TuneCommand::Unlock => {
                self.pid_gains_locked = false;
                info!("TUNE: host PID gains accepted again");
                Ok(())
            }
            TuneCommand::Status => {
                self.send_tune_status();
                Ok(())
            }
        }
    }

    fn handle_start_roast(&mut self, now: Instant) -> Result<(), RoasterError> {
        // S2: START is not a recovery path. While a safety latch is armed the
        // command is rejected so a serial client cannot re-energize without
        // the operator first issuing `PID;OFF`. The whitelist above already
        // rejects it; this guard is defense-in-depth for direct handler calls.
        if self.status.fault_condition || self.safety.is_emergency_active() {
            warn!("START rejected: fault condition active (recover with PID;OFF)");
            return Err(RoasterError::InvalidState {
                source: Some("fault_condition_active"),
            });
        }
        // Gate by *state*: a START during an actually-active roast
        // (Heating/Stable) is "ignored"; every other unlatched state
        // (Idle-with-PID, Idle-manual, Preheating) takes the full handoff.
        // Otherwise `PID;SV` or `OT1` issued in Idle would swallow START, and
        // `profile_start_time` would stay unset, leaving the temporal
        // backstops (comms-idle, MAX_ROAST_TIME_SECS) and charge detection
        // inert for that roast.
        if matches!(self.state, RoasterState::Heating | RoasterState::Stable) {
            info!(
                "Artisan+ START ignored - roast already active (state={:?})",
                self.state
            );
            self.status.ssr_hardware_status = self.actuator.get_ssr_hardware_status();
        } else {
            // PREHEAT → START handoff. If we were preheating, the PID was
            // already enabled by `handle_preheat`; here we transition to
            // `Heating`, fix `profile_start_time` (so MAX_ROAST_TIME_SECS /
            // charge detection come alive), load the profile's t=0 target (or
            // zero-profiled), and turn on continuous output.
            //
            // A new roast start drops the cooldown latch — re-energizing
            // deliberately, so airflow follows the new roast.
            //
            // S2: START does NOT clear a safety latch. After a STOP/latch the
            // operator must send `PID;OFF` first; only then does START begin a
            // new roast. This keeps a serial client from bypassing the
            // diagnosis of an over-temp or a stuck SSR.
            self.start_roast_handoff(false, now)?
        }
        Ok(())
    }

    /// `PID;ON` (or `PID,ON`) — enable firmware PID like `START`, but NEVER
    /// a recovery: while an emergency/fault latch is armed the command is
    /// rejected (H11), so an automatic Artisan event such as pidOnCHARGE
    /// cannot re-energize the heater without an operator decision. The
    /// latch whitelist in `process_artisan_command` already rejects `PidOn`
    /// while `fault_condition` holds; the guard below is defense-in-depth
    /// for any path that reaches the handler with the latch armed.
    fn handle_pid_on(&mut self, now: Instant) -> Result<(), RoasterError> {
        if self.status.fault_condition || self.safety.is_emergency_active() {
            warn!("PID;ON rejected: fault condition active (use PID;OFF to recover)");
            return Err(RoasterError::InvalidState {
                source: Some("fault_condition_active"),
            });
        }
        if matches!(self.state, RoasterState::Heating | RoasterState::Stable) {
            if self.status.pid_enabled {
                info!(
                    "Artisan+ PID;ON ignored - PID already active (state={:?})",
                    self.state
                );
            } else {
                // F-C5: the operator took over with OT1 mid-roast; PID;ON
                // hands control back to the PID toward the last setpoint.
                let target =
                    if crate::config::constants::is_valid_target_temp(self.status.target_temp) {
                        self.status.target_temp
                    } else {
                        crate::config::constants::DEFAULT_TARGET_TEMP
                    };
                let target = self.cap_pid_target(target);
                self.resume_pid_bumpless(target)?;
                // M-7: a charge that happened during the takeover re-arms RoR-follow.
                self.maybe_resume_ror_follow();
                info!(
                    "Artisan+ PID;ON - PID resumed at {:.1}°C (bumpless)",
                    target
                );
            }
            self.status.ssr_hardware_status = self.actuator.get_ssr_hardware_status();
        } else {
            self.start_roast_handoff(true, now)?
        }
        Ok(())
    }

    fn handle_set_heater(&mut self, value: u8, current_time: Instant) -> Result<(), RoasterError> {
        self.forward_artisan_manual_command(
            crate::config::RoasterCommand::SetHeaterManual(value),
            current_time,
        )?;
        // H3: re-energizing from the sliders is a deliberate new batch —
        // hand the fan back to the operator instead of pinning it at the
        // cooldown 100 %. (FAN_MIN_SAFETY_PCT still applies while heating.)
        // A cut to 0 % keeps the latch: cooling a hot drum still needs air.
        if value > 0 {
            self.cooling_active = false;
        }
        info!("Artisan+ heater command processed: {}%", value);
        Ok(())
    }

    fn handle_set_fan(&mut self, value: u8, current_time: Instant) -> Result<(), RoasterError> {
        self.forward_artisan_manual_command(
            crate::config::RoasterCommand::SetFanManual(value),
            current_time,
        )?;

        info!("Artisan+ fan command processed: {}%", value);
        Ok(())
    }

    fn handle_set_fan_speed(
        &mut self,
        value: u8,
        was_clamped: bool,
        current_time: Instant,
    ) -> Result<(), RoasterError> {
        // Spec F4.8: OT2 is a fan-override command. It must NOT change the heater
        // state or affect PID status. Just forward the fan command and notify.
        self.forward_artisan_manual_command(
            crate::config::RoasterCommand::SetFanManual(value),
            current_time,
        )?;

        if was_clamped {
            // Notify Artisan that fan was clamped but heater/PID remain unaffected.
            self.send_ot2_clamped_notification(value);
            info!(
                "Artisan+ OT2 fan clamped to {}% (heater/PID unchanged)",
                value
            );
        } else {
            info!("Artisan+ OT2 fan command processed: {}%", value);
        }
        Ok(())
    }

    fn handle_stop(&mut self) -> Result<(), RoasterError> {
        info!("Artisan+ STOP - stopping roast");
        self.stop_streaming()?;
        crate::logging::roast_logger::stop_roast();
        self.actuator.rearm_heater_hardware_status(&mut self.status);
        Ok(())
    }

    fn handle_emergency_stop(&mut self) -> Result<(), RoasterError> {
        // Latch the emergency and DO NOT un-latch it as a side effect.
        // Recovery is reserved for the explicit `RoasterCommand::StopRoast`
        // path → `clear_emergency_explicit()`.
        self.safety.activate_emergency();
        self.status.fault_condition = true;
        self.state = RoasterState::Error;
        self.status.state = RoasterState::Error;

        // Cut the heater directly and force the fan to 100% to cool the hot
        // bean mass. Fan persistence during the cooldown is enforced in
        // `update_control`, so this 100% is sticky.
        //
        // Use the shared retried force methods; the fan failure escalates to
        // an `Err` so the control loop emits an ERR to Artisan ("no fan means
        // unsafe to continue", same rule as `stop_streaming`).
        let heater_off_ok = self.actuator.force_heater_off(&mut self.status);
        let fan_ok = self.actuator.force_fan_100(&mut self.status);

        // Stop streaming the protocol output without touching the latch.
        self.dispatch.stop_streaming(&mut self.status);
        // Zero the published duty ONLY when the off-write actually reached
        // the SSR — same rule as `RoasterControl::stop_streaming` and
        // `ActuatorController::emergency_shutdown`. On failure the last duty
        // stays on the wire next to the honest `ssr_hardware_status = Error`,
        // and the next control tick escalates the failed
        // `apply_guarded_heater(0.0)` to the "Heater control failure"
        // emergency.
        if heater_off_ok {
            self.status.ssr_output = 0.0;
        }
        crate::logging::roast_logger::stop_roast();

        if !fan_ok {
            log::error!(
                "Emergency stop: fan FAILED to reach 100% after {} retries — unsafe to continue",
                crate::config::constants::EMERGENCY_FAN_RETRIES
            );
            return Err(RoasterError::HardwareError {
                source: Some("emergency_stop_fan_failed"),
            });
        }

        info!("Artisan+ emergency stop - latched, heater off, fan 100% (recovery via PID;OFF)");
        Ok(())
    }

    fn handle_increase_heater(&mut self, current_time: Instant) -> Result<(), RoasterError> {
        self.forward_artisan_manual_command(
            crate::config::RoasterCommand::IncreaseHeater,
            current_time,
        )?;
        // H3: UP is always a deliberate heat-up — same new-batch handoff as
        // `handle_set_heater`: release the cooldown fan latch.
        self.cooling_active = false;
        info!("Artisan+ UP command processed");
        Ok(())
    }

    fn handle_decrease_heater(&mut self, current_time: Instant) -> Result<(), RoasterError> {
        self.forward_artisan_manual_command(
            crate::config::RoasterCommand::DecreaseHeater,
            current_time,
        )?;
        info!("Artisan+ DOWN command processed");
        Ok(())
    }

    fn handle_status_report(&mut self) -> Result<(), RoasterError> {
        self.status.ssr_hardware_status = self.actuator.get_ssr_hardware_status();

        // STATUS response is emitted by control_loop_task after command returns Ok(()).
        // Sending it here would produce a duplicate.

        debug!(
            "STATUS command - SSR status: {:?}",
            self.status.ssr_hardware_status
        );
        Ok(())
    }

    fn handle_read_status(&mut self) -> Result<(), RoasterError> {
        self.status.ssr_hardware_status = self.actuator.get_ssr_hardware_status();

        let response =
            crate::output::artisan::ArtisanFormatter::format_read_response_full(&self.status);

        let parts: heapless::Vec<&str, 8> = response.split(',').take(8).collect();
        let expected = if self.status.pid_enabled { 8 } else { 5 };
        if response.trim().is_empty() || parts.len() != expected {
            error!(
                "Malformed READ response from ArtisanFormatter: expected {} values, got {}",
                expected,
                parts.len()
            );
        }

        debug!(
            "READ command - SSR status: {:?}, response generated",
            self.status.ssr_hardware_status
        );
        Ok(())
    }

    fn handle_chan(&mut self, code: u16) -> Result<(), RoasterError> {
        // T8 (audit 2026-12-09): the hardware has a FIXED mapping — physical
        // channel 1 = ET, channel 2 = BT. Refuse any other ET/BT assignment
        // instead of acknowledging it and silently swapping the curves.
        // '0' means "None" in Artisan.
        let et_digit = (code / 1000) % 10;
        let bt_digit = (code / 100) % 10;
        if !matches!(et_digit, 0 | 1) || !matches!(bt_digit, 0 | 2) {
            warn!(
                "CHAN;{:04} rejected: only ET=1 and BT=2 (or 0 = none) are supported",
                code
            );
            return Err(RoasterError::InvalidState {
                source: Some("chan_mapping_unsupported"),
            });
        }
        // S10: `CHAN;<code>` is a compound request, not a pure poll rate.
        // Store the raw code (the last two digits encode the CH3/CH4 mask
        // consumed by `read_extra_channels`) and acknowledge it verbatim; the
        // emitter keeps its own 1 Hz cadence regardless of the requested rate.
        self.status.chan_request_code = code;
        let ack = crate::output::artisan::ArtisanFormatter::format_chan_ack(code);
        self.send_text_response(ack.as_str());
        debug!("Chan command received - sent ack for code {}", code);
        Ok(())
    }

    fn handle_run_regression(&mut self) -> Result<(), RoasterError> {
        // Reply explicitly depending on whether the `regression` feature is
        // compiled into the build, so Artisan gets feedback about whether the
        // regression ran.
        #[cfg(all(target_arch = "riscv32", feature = "regression"))]
        {
            // BUG-2d-1 (audit 2026-10-16): signal the runner HERE, under the
            // roaster mutex (the latch gate above has already rejected the
            // command while armed — H14), and acknowledge only when the
            // capacity-1 trigger accepted the request. Two `REG` lines
            // drained in the same tick: the first enqueues (`OK`), the second
            // gets `ERR regression_busy` instead of a second `OK` ack for a
            // run that never started.
            if crate::safety::regression::request_regression() {
                self.send_text_response("OK regression_started");
                info!("Artisan regression command received");
            } else {
                self.send_text_response("ERR regression_busy");
                warn!("Artisan regression command ignored: a run is already pending");
            }
        }
        #[cfg(not(all(target_arch = "riscv32", feature = "regression")))]
        {
            self.send_text_response("ERR regression_disabled");
            warn!("REG command received but regression feature is not enabled");
        }
        Ok(())
    }

    fn handle_units(
        &mut self,
        is_fahrenheit: bool,
        current_time: Instant,
    ) -> Result<(), RoasterError> {
        let cmd = crate::config::RoasterCommand::SetUnits(is_fahrenheit);
        let result = self.forward_artisan_manual_command(cmd, current_time);
        if result.is_ok() {
            // Artisan's ArduinoTC4 handshake check only accepts an empty or
            // '#'-prefixed line (`Arduino could not set temperature unit`).
            // The reference TC4 firmware answers with `# Changed units to
            // C/F`; reply with a '#'-prefixed ack so the initialisation
            // completes and READ polling starts.
            let ack = crate::output::artisan::ArtisanFormatter::format_handshake_ack();
            self.send_text_response(ack.as_str());
        }
        result
    }

    fn handle_set_streaming(&mut self, enabled: bool) -> Result<(), RoasterError> {
        if enabled {
            self.dispatch
                .get_output_manager_mut()
                .enable_continuous_output();
            info!("Continuous telemetry enabled (STREAM;ON)");
        } else {
            self.dispatch
                .get_output_manager_mut()
                .disable_continuous_output();
            info!("Continuous telemetry disabled (STREAM;OFF)");
        }
        // '#'-prefixed ack: this is an extension command for custom clients,
        // but keeping the handshake-shaped ack lets any line-oriented peer
        // treat it uniformly.
        let ack = crate::output::artisan::ArtisanFormatter::format_handshake_ack();
        self.send_text_response(ack.as_str());
        Ok(())
    }

    fn handle_filt(&mut self, val: u8) -> Result<(), RoasterError> {
        // Record the requested filter value on the status — the firmware
        // applies its internal EMA alpha, but the host's request stays
        // observable.
        self.status.requested_filter = val;
        // Same handshake shape as `handle_units`: a '#'-prefixed ack satisfies
        // Artisan's `#`/empty contract (the reference TC4 firmware is silent
        // here).
        let ack = crate::output::artisan::ArtisanFormatter::format_handshake_ack();
        self.send_text_response(ack.as_str());
        debug!("Filt command received - sent handshake ack");
        Ok(())
    }

    fn handle_set_pid_gain(&mut self, kp: f32, ki: f32, kd: f32) -> Result<(), RoasterError> {
        if self.pid_gains_locked {
            info!("PID gains from host ignored - locked by TUNE (send TUNE;UNLOCK)");
            return Ok(());
        }
        self.dispatch.set_pid_gains(kp, ki, kd)?;
        info!("PID gains updated: Kp={}, Ki={}, Kd={}", kp, ki, kd);
        Ok(())
    }

    fn handle_set_target_temp(&mut self, target: f32) -> Result<(), RoasterError> {
        // Artisan reports setpoints in its own display units. When the host
        // app is in °F mode, `PID;SV;250` means 250 °F (~121 °C), not 250 °C.
        // Convert input → °C *before* validating and storing.
        let target_celsius = self
            .status
            .temperature_settings
            .convert_from_display(target);

        if !crate::config::constants::is_valid_target_temp(target_celsius) {
            warn!(
                "SetTargetTemp rejected: {:.1}°C (raw input {:.1}) outside valid range (50–300°C)",
                target_celsius, target,
            );
            return Err(RoasterError::InvalidState {
                source: Some("target_temp_out_of_range"),
            });
        }
        // DIFF E3: an explicit setpoint is an operator override of RoR-follow
        // once it ramps. P-17 (audit 2026-10-06): before the turning point the
        // follower does not own the setpoint yet, and Artisan's first PID ON
        // sends PID;SV right after PID;ON (pidOnCHARGE) — keep the follower.
        // R-4 (audit 2026-10-09): ...except in the first ramp steps, where it
        // is the tail of Artisan's PID ON burst (`in_sv_grace`).
        self.batch.on_setpoint_override();
        let target_celsius = self.cap_pid_target(target_celsius);
        self.status.target_temp = target_celsius;
        // Remember the host setpoint: `PID;ON` / `START` will start from it.
        self.host_sv = Some(target_celsius);
        if matches!(self.state, RoasterState::Heating | RoasterState::Stable)
            && !self.status.pid_enabled
        {
            // F-C6: SV during a manual takeover mid-roast → bumpless resume.
            self.resume_pid_bumpless(target_celsius)?;
        } else if self.status.pid_enabled {
            // PID already running: just move the setpoint.
            self.enable_pid_control(target_celsius)?;
        } else {
            // Audit 2026-12-09 (T1): TC4 semantics. With the firmware PID OFF,
            // `PID;SV` only records the setpoint. It must NOT energize the
            // heater nor leave manual mode — Artisan sends `PID;SV` on every
            // SV slider move without checking whether the PID is on.
            info!(
                "PID;SV with PID off: setpoint {:.1}°C stored, heater unchanged",
                target_celsius
            );
        }
        info!(
            "Target temperature set to {:.1}°C (raw input: {:.1})",
            target_celsius, target
        );
        Ok(())
    }

    fn handle_set_profile(&mut self) -> Result<(), RoasterError> {
        let taken = crate::input::parser::take_profile();
        if let Some(mut profile) = taken {
            // PROFILE setpoints arrive in the host's display units (same
            // convention as SetTargetTemp / Preheat). Convert each setpoint to
            // °C before validating and storing; otherwise a °F user sending
            // `60,300` meaning 300 °F (≈149 °C) would have it stored as a
            // 300 °C target.
            for sp in profile.setpoints.iter_mut() {
                let converted = self
                    .status
                    .temperature_settings
                    .convert_from_display(sp.temperature);
                if !crate::config::constants::is_valid_target_temp(converted) {
                    warn!(
                        "Profile rejected: setpoint {:.1} (raw) → {:.1}°C at {}s outside valid range (50–300°C)",
                        sp.temperature, converted, sp.time_secs,
                    );
                    return Err(RoasterError::InvalidState {
                        source: Some("profile_temp_out_of_range"),
                    });
                }
                sp.temperature = converted;
            }
            let count = profile.setpoints.len();
            self.active_profile = Some(profile);
            info!("Profile loaded: {} setpoints", count);
        } else {
            warn!("SetProfile received but no profile data in parser buffer");
        }
        Ok(())
    }

    fn handle_dump_log(&mut self) -> Result<(), RoasterError> {
        // Start every dump clean so a second `#DUMP` request mid-drain (or a
        // dump requested right after a roast finished) does not splice two
        // partial dumps together. The deque is sized to hold a full ring
        // (LOG_CAPACITY+1 rows), and `roast_logger::dump()` preserves the
        // roast's tail when the output buffer would overflow.
        self.dump_pending.clear();
        let dump = crate::logging::roast_logger::dump();
        for line in dump.split('\n') {
            if line.is_empty() {
                continue;
            }
            if let Ok(msg) =
                heapless::String::<{ crate::logging::roast_logger::DUMP_ROW_CAPACITY }>::try_from(
                    line,
                )
            {
                // Deque sized for a full ring; push_back should not fail in
                // practice. If it ever does (defensive), the front rows are
                // the dump header + earliest samples — drop the row rather
                // than truncate the irreplaceable tail.
                let _ = self.dump_pending.push_back(msg);
            }
        }
        info!(
            "Roast log dump requested ({} rows queued)",
            self.dump_pending.len()
        );
        Ok(())
    }

    fn handle_preheat(&mut self, target: f32) -> Result<(), RoasterError> {
        // S2: PREHEAT is not a recovery path either. See `handle_start_roast`;
        // `PID;OFF` is the only sanctioned un-latch command.
        if self.status.fault_condition || self.safety.is_emergency_active() {
            warn!("PREHEAT rejected: fault condition active (recover with PID;OFF)");
            return Err(RoasterError::InvalidState {
                source: Some("fault_condition_active"),
            });
        }
        // Gate by *state*: a PREHEAT during an actually-active roast
        // (Heating/Stable) is "ignored", mirroring `handle_start_roast`'s
        // START gate. Without the gate the state would degrade to
        // `Preheating` mid-roast with the heater energized, silently
        // disarming the RoR guard (armed only in Heating/Stable — plus
        // Idle-with-PID), the MAX_ROAST_TIME / manual-session budgets
        // (Preheating-exempt) and charge detection, while the host sees a
        // plain Ok. A latched device is rejected earlier by the S2 guard, so
        // only unlatched Heating/Stable states reach this gate.
        if matches!(self.state, RoasterState::Heating | RoasterState::Stable) {
            info!(
                "Artisan+ PREHEAT ignored - roast already active (state={:?})",
                self.state
            );
            self.status.ssr_hardware_status = self.actuator.get_ssr_hardware_status();
            return Ok(());
        }
        // Convert the incoming target from the host's display units to °C,
        // then validate against the same range as SetTargetTemp. Artisan in
        // °F mode reports the preheat target in °F; storing 250 °F as 250 °C
        // is a safety bug.
        let target_celsius = self
            .status
            .temperature_settings
            .convert_from_display(target);

        if !crate::config::constants::is_valid_target_temp(target_celsius) {
            warn!(
                "Preheat rejected: {:.1}°C (raw input {:.1}) outside valid range (50–300°C)",
                target_celsius, target,
            );
            return Err(RoasterError::InvalidState {
                source: Some("preheat_target_out_of_range"),
            });
        }

        let target_celsius = self.cap_pid_target(target_celsius);
        // M-3 (audit 2026-10-06): a CHARGE marker that predates this PREHEAT
        // belongs to an earlier session; markers sent during Preheating are
        // still kept for the following START / PID;ON. R-5 (audit
        // 2026-10-09): a PREHEAT re-sent DURING Preheating (new target) is the
        // same session — keep its marker.
        let already_preheating = matches!(self.state, RoasterState::Preheating);
        self.batch.on_preheat(already_preheating);
        self.preheat_target = Some(target_celsius);
        // Drop the cooldown latch on a deliberate re-energize — same
        // justification as `handle_start_roast`. Otherwise a consecutive batch
        // (`OFF` at BT≈205 °C → cooling latch armed → `PREHEAT;180` immediate)
        // would keep the fan forced to 100 % while the PID heats against
        // maximum airflow, and since the heater keeps BT >
        // COOLING_RELEASE_BEAN_TEMP_C the latch could never release for the
        // whole preheat.
        self.cooling_active = false;
        self.state = RoasterState::Preheating;
        self.status.state = RoasterState::Preheating;
        self.enable_pid_control(target_celsius)?;
        // N1: the PID rule must not inherit a manual-phase detector clock.
        self.reset_probe_stuck_detector();
        self.dispatch
            .get_output_manager_mut()
            .disable_continuous_output();
        info!(
            "Preheat started — target {:.1}°C (raw input: {:.1})",
            target_celsius, target
        );
        Ok(())
    }

    fn handle_set_fan_profile(&mut self) -> Result<(), RoasterError> {
        let taken = crate::input::parser::fan_profile_take();
        if let Some(profile) = taken {
            let count = profile.setpoints.len();
            self.fan_profile = Some(profile);
            info!("Fan profile loaded: {} setpoints", count);
        } else {
            warn!("SetFanProfile received but no fan profile data in buffer");
        }
        Ok(())
    }

    fn handle_set_pid_channel(&mut self, ch: u8) -> Result<(), RoasterError> {
        // R-6 (audit 2026-10-09): TUNE gains were identified on the previous
        // channel's plant. A real channel change hands gains back to the host
        // (its next PID;T applies); re-sending the same channel keeps them.
        if ch != self.status.pid_channel && self.pid_gains_locked {
            self.pid_gains_locked = false;
            info!("PID channel changed - tuned gains unlocked (host PID;T applies again)");
        }
        self.status.pid_channel = ch;
        // N9: the PV jumps BT↔ET; do not derive across the switch.
        self.dispatch.reset_pid_derivative();
        if ch == 1 {
            // DIFF E3: the RoR profile is a BT rate; never follow it on ET.
            self.stop_ror_follow();
        }
        info!(
            "PID input channel set to {} ({})",
            ch,
            if ch == 1 {
                "ET"
            } else if ch == 2 {
                "BT"
            } else {
                "other"
            }
        );
        Ok(())
    }

    fn handle_set_pid_cycle_time(&mut self, ms: u32) -> Result<(), RoasterError> {
        // S9: defense-in-depth clamp. The parser already rejects `PID;CT`
        // outside the accepted range, but any internal caller that bypasses it
        // must not be able to freeze the throttle on `u32::MAX` (or hammer it
        // at 0 ms). Clamp and report the value actually in effect.
        let clamped = ms.clamp(
            crate::config::constants::PID_CYCLE_TIME_MIN_MS,
            crate::config::constants::PID_CYCLE_TIME_MAX_MS,
        );
        if clamped != ms {
            warn!(
                "PID cycle time {}ms out of range, clamped to {}ms",
                ms, clamped
            );
        }
        self.dispatch.set_pid_cycle_time(clamped);
        self.status.pid_cycle_time_ms = clamped;
        info!("PID cycle time set to {}ms", clamped);
        Ok(())
    }

    fn handle_set_pid_output_limits(&mut self, min: f32, max: f32) -> Result<(), RoasterError> {
        self.dispatch.set_pid_output_limits(min, max);
        // Echo the PID's post-clamp/swap limits, not the raw inputs. Raw
        // inputs like PID;LIMIT;-50;200 or PID;LIMIT;80;20 would mislead
        // telemetry; the PID uses [0,100] and [20,80] respectively.
        let (actual_min, actual_max) = self.dispatch.pid_output_limits();
        self.status.pid_output_min = actual_min;
        self.status.pid_output_max = actual_max;
        info!(
            "PID output limits set to {:.1}% – {:.1}%",
            actual_min, actual_max
        );
        Ok(())
    }
}
