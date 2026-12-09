//! Configuration constants and shared control/state types for LibreRoaster.
//!
//! Pin assignments, PWM/SSR timing, PID sample and sensor-conversion windows,
//! safety thresholds (overtemp, RoR guards, probe-stuck, comms-idle, watchdog),
//! and the `ArtisanCommand`/`RoasterCommand`/`RoasterState` protocol + state
//! enums plus the `SystemStatus`/`TemperatureSettings` telemetry structures.

// GPIO Pin Assignments for LibreRoaster ESP32-C3
// These pins are optimized for the ESP32-C3 capabilities and coffee roaster application
// Note: ESP32-C3 has strapping pins (GPIO2, GPIO8, GPIO9). GPIO2 must be avoided.
// GPIO9 is a strapping pin but is used for FAN PWM in this project;
// ensure the external fan driver does not force an invalid strap level during reset/boot.
//
// SPI2 (FSPI) IO MUX functions on ESP32-C3:
//   FSPICLK (SCK)  : GPIO6
//   FSPID   (MOSI) : GPIO7
//   FSPIQ   (MISO) : GPIO2 (strapping, avoid) → use GPIO5 via GPIO Matrix

/// SPI clock — FSPI SCK on GPIO6 (IO MUX).
pub const SPI_SCLK_PIN: u8 = 6;
/// SPI MOSI — FSPI D (MOSI) on GPIO7 (IO MUX).
pub const SPI_MOSI_PIN: u8 = 7;
/// SPI MISO — routed to GPIO5 via GPIO Matrix to avoid FSPIQ strap GPIO2.
pub const SPI_MISO_PIN: u8 = 5;
/// Chip-select for bean (BT) MAX31856 on GPIO4.
pub const THERMOCOUPLE_BT_CS_PIN: u8 = 4;
/// Chip-select for env (ET) MAX31856 on GPIO3.
pub const THERMOCOUPLE_ET_CS_PIN: u8 = 3;
/// SSR zero-cross heater drive — LEDC 5 Hz PWM on GPIO10.
pub const SSR_CONTROL_PIN: u8 = 10;
/// Heat-current sense input on GPIO1 — `Pull::Up`, `LOW = heat` (current flowing).
pub const HEAT_DETECTION_PIN: u8 = 1;
/// Fan drive — LEDC 25 kHz PWM on GPIO9 (strapping pin; external driver must not pull low at boot).
pub const FAN_PWM_PIN: u8 = 9;
/// Status LED on GPIO8 — active-high (`Level::High` = on, see `status_led::pattern_for`).
pub const STATUS_LED_PIN: u8 = 8;
/// UART0 TX on GPIO21.
pub const UART_TX_PIN: u8 = 21;
/// UART0 RX on GPIO20.
pub const UART_RX_PIN: u8 = 20;

pub const FAN_PWM_FREQUENCY_HZ: u32 = 25000;
/// SSR control cycle frequency in Hz.
///
/// 5 Hz = 200 ms period (20 AC half-cycles at 50 Hz mains). Compatible with
/// zero-cross SSRs (SSR-25DA, etc.). Minimum achievable on ESP32-C3 at 14-bit
/// resolution (APBClk 80 MHz, max LEDC divider 262 143, no REF_TICK available).
pub const SSR_CONTROL_CYCLE_HZ: u32 = 5;
pub const FAN_LEDC_CHANNEL: u8 = 0;
pub const SSR_LEDC_CHANNEL: u8 = 1;
pub const SSR_LEDC_TIMER: u8 = 0;
pub const FAN_LEDC_TIMER: u8 = 1;
/// SSR LEDC duty resolution in bits (14-bit → 16 384 steps).
pub const SSR_PWM_RESOLUTION: u8 = 14;
/// Fan LEDC duty resolution in bits (8-bit → 256 steps).
pub const FAN_PWM_RESOLUTION: u8 = 8;

/// Minimum fan speed (%) enforced whenever the heater is energized. With no
/// `OT2` / `FANPROFILE` the manual fan selector defaults to 0.0, so a PID
/// roast (SETTARGET+START, or PREHEAT without a fan profile) could otherwise
/// run the SSR at up to 100 % with zero airflow every tick. This floor is a
/// one-way safety valve on heater-on / fan-off only: any commanded fan at or
/// above the floor passes through untouched, and fan control below this value
/// while the heater fires is not permitted (an explicit `OT2 0` with heat
/// on is overridden).
pub const FAN_MIN_SAFETY_PCT: f32 = 20.0;
/// Minimum interval between SSR duty updates in ms.
pub const SSR_CYCLE_GUARD_MS: u32 = 100;
/// Maximum allowed drift between commanded and actual LEDC duty (raw ticks).
/// At 14-bit, 128 ticks ≈ 0.78 % of full scale.
pub const SSR_DUTY_TOLERANCE_TICKS: u16 = 128;
/// Minimum non-zero duty in raw ticks. At 14-bit / 5 Hz, one full PWM
/// cycle is 200 ms; one AC half-cycle at 50 Hz mains is 10 ms. With a
/// non-zero-cross-synchronised LEDC output, a ~2.4 ms ON pulse (193 ticks)
/// only coincides with a zero crossing ~25-30 % of the time, so a zero-cross
/// SSR fires erratically at very low commanded power. The floor is one AC
/// half-cycle (10 ms ≈ 819 ticks at 14-bit / 5 Hz) so a zero-cross SSR
/// reliably lands at least one half-cycle of mains on every active PWM
/// period, giving a deterministic minimum delivered power. Use 1639 (a full
/// 20 ms mains cycle) if DC bias across the mains is a concern on the target SSR.
/// 5 % of 14 bits = 819 ticks ≈ 9.99 ms — still one 50 Hz half-cycle (within 0.1 %), which makes the 5 % UP/DOWN step deliverable. 1–4 % still snap to 0.
pub const SSR_MIN_DUTY_TICKS: u16 = 819;

pub const DEFAULT_TARGET_TEMP: f32 = 225.0;
// `MAX_TEMP` feeds `MAX_TARGET_TEMP`, so editing it changes what
// SETTARGET/PREHEAT/PROFILE accept.
pub const MAX_TEMP: f32 = 300.0;
/// Sensor plausibility floor (°C): readings below are rejected as `OutOfRange`.
pub const MIN_VALID_TEMP: f32 = -50.0;
/// Sensor plausibility ceiling (°C): readings above are rejected as `OutOfRange`.
pub const MAX_VALID_TEMP: f32 = 350.0;

/// PID control loop sample time in milliseconds.
/// Sensor conversion (~210 ms, `MAX31856_CONVERSION_TIME_MS`) exceeds this
/// interval; see stale-data guard in `update_control()` (`TEMP_VALIDITY_TIMEOUT_MS`).
pub const PID_SAMPLE_TIME_MS: u32 = 100;
/// Lowest accepted `PID;CT` cycle time in milliseconds. Anything shorter has
/// no regulatory value and would run the PID on the same sensor sample.
pub const PID_CYCLE_TIME_MIN_MS: u32 = 10;
/// Highest accepted `PID;CT` cycle time in milliseconds. Beyond this the
/// throttle stops recomputing the PID between control-loop ticks, freezing
/// regulation on the last output.
pub const PID_CYCLE_TIME_MAX_MS: u32 = 60_000;
/// MAX31856 thermocouple read time in milliseconds (legacy interval).
/// Kept for API compatibility; the real one-shot wait is
/// `MAX31856_CONVERSION_TIME_MS` (210 ms). Exceeds `PID_SAMPLE_TIME_MS`;
/// stale-data guard prevents PID from using old readings.
pub const TEMPERATURE_READ_INTERVAL_MS: u32 = 160;
/// MAX31856 one-shot conversion wait at 50 Hz notch filter, in milliseconds.
///
/// The datasheet specifies up to 185 ms for a 50 Hz-filtered conversion. We
/// add a margin (25 ms) to ensure the conversion-complete bit is set before
/// we read the result registers. The wait must exceed the 50 Hz conversion
/// time — reading earlier returns the *previous* conversion's temperature
/// (stale data with no error indication).
pub const MAX31856_CONVERSION_TIME_MS: u64 = 210;

/// Safety: over-temperature emergency cutoff in °C.
/// Triggers `emergency_shutdown("Over-temperature detected")` (or
/// `"Temperature exceeds valid range"` for out-of-band samples). 40 °C below
/// `MAX_TEMP` (300 °C) and 90 °C below `MAX_VALID_TEMP` (350 °C); 35 °C above
/// the default target (225 °C) to avoid false trips on dark-roast profiles.
/// See `roaster_control::update_control` and
/// `SensorController::update_temperatures`.
pub const OVERTEMP_THRESHOLD: f32 = 260.0;
/// Over-temperature emergency cutoff for the ENVIRONMENT (ET) probe, in °C.
/// ET reads drum air / exhaust / heater outlet depending on probe placement
/// and legitimately runs hotter than BT; sharing BT's 260 °C cutoff aborted
/// normal roasts (F-C1, audit 2026-10-05). PROVISIONAL: measure the real ET
/// peak of the machine on the bench (preheat + dark roast) and keep at least
/// 20 °C of margin above it.
pub const ET_OVERTEMP_THRESHOLD: f32 = 300.0;
const _: () = {
    assert!(ET_OVERTEMP_THRESHOLD >= OVERTEMP_THRESHOLD);
    assert!(ET_OVERTEMP_THRESHOLD <= MAX_TEMP);
    assert!(ET_OVERTEMP_THRESHOLD < MAX_VALID_TEMP);
};
/// Minimum gap (°C) between the highest PID setpoint and the over-temperature
/// cutoff of the channel the PID regulates. A setpoint at the cutoff would
/// latch the emergency on the first overshoot.
pub const TARGET_OVERTEMP_MARGIN_C: f32 = 10.0;

/// Highest setpoint the firmware PID may chase on `pid_channel`
/// (1 = ET, anything else = BT, the conservative default).
pub fn max_pid_target_for_channel(pid_channel: u8) -> f32 {
    if pid_channel == 1 {
        ET_OVERTEMP_THRESHOLD - TARGET_OVERTEMP_MARGIN_C
    } else {
        OVERTEMP_THRESHOLD - TARGET_OVERTEMP_MARGIN_C
    }
}
const _: () = assert!(DEFAULT_TARGET_TEMP <= OVERTEMP_THRESHOLD - TARGET_OVERTEMP_MARGIN_C);
/// Maximum age of a temperature sample before the PID treats it as stale
/// and forces a safety hold. Tolerates 2 fully-missed ticks (H9): the sample
/// is stamped BEFORE the 210 ms conversion wait, so at the ~310 ms cadence
/// the age at the check is n·≈320 ms + ≈210 ms — 2 misses ≈ 850 ms (held),
/// 3 misses ≈ 1170 ms (latch). Raise to 1300 to really cover ~3 misses.
pub const TEMP_VALIDITY_TIMEOUT_MS: u32 = 1000;

/// Bean temperature (°C) below which the post-STOP cooldown fan latch
/// releases. Beans below this temperature are cool enough that
/// forced airflow is no longer safety-critical, so the operator may resume
/// manual fan control. While the cooldown latch is active the fan stays at
/// 100% every tick regardless of the manual setting or fan profile.
pub const COOLING_RELEASE_BEAN_TEMP_C: f32 = 60.0;

/// Soft RoR guard threshold in °C/s (0.75 °C/s = 45 °C/min). Rates between
/// this value and `MAX_BT_RATE_OF_RISE_HARD` latch only after
/// `ROR_SOFT_DEBOUNCE_LIMIT` consecutive ticks. Calibrated (H6b) so
/// aggressive light-roast turnarounds (peaks 30–35 °C/min ≈ 0.5–0.6 °C/s)
/// stay tolerated, while a sustained marginal climb still aborts. A genuine
/// runaway crosses into the hard band quickly, and the overtemp backstop
/// (260 °C) covers slow climbs below this threshold. Provisional pending
/// hardware calibration (HIL).
pub const MAX_BT_RATE_OF_RISE: f32 = 0.75;
/// Hard RoR guard threshold in °C/s (1.0 °C/s = 60 °C/min). No legitimate
/// roast phase sustains this: rates above it latch after the FAST debounce
/// (`ROR_EXCEEDED_CONSECUTIVE_LIMIT`). Both thresholds are provisional
/// pending hardware calibration (HIL).
pub const MAX_BT_RATE_OF_RISE_HARD: f32 = 1.0;
/// Consecutive RoR exceedances required before emergency shutdown in the
/// HARD band (> `MAX_BT_RATE_OF_RISE_HARD`) — ~1 s at the ~310 ms control
/// cadence. Prevents false triggers from single-spike sensor glitches.
pub const ROR_EXCEEDED_CONSECUTIVE_LIMIT: u8 = 3;
/// Consecutive RoR exceedances required before emergency shutdown in the
/// SOFT band (`MAX_BT_RATE_OF_RISE`..=`MAX_BT_RATE_OF_RISE_HARD`) — ~3.7 s
/// sustained at the ~310 ms control cadence. A brief light-roast turnaround
/// spike stays tolerated; a sustained marginal climb still aborts.
/// Provisional pending hardware calibration (HIL).
pub const ROR_SOFT_DEBOUNCE_LIMIT: u8 = 12;

/// The BT reading must vary by more than this many °C to count as a
/// live probe. A shorted thermocouple reads a flat ~0 °C — a VALID
/// temperature with no MAX31856 fault bit; a broken probe holds any flat
/// value. 1 °C over 2 minutes is far less than any real probe moves at
/// ≥ 50 % heater.
pub const PROBE_STUCK_VARIATION_C: f32 = 1.0;
/// Consecutive seconds of flat BT with the heater on before the
/// probe-stuck detector reacts. In firmware-PID mode this is the emergency
/// latch threshold; in manual / Artisan software-PID mode it is the
/// WIRE-WARNING threshold — the latch lands at
/// `PROBE_STUCK_MANUAL_LATCH_SECS` instead.
pub const PROBE_STUCK_TIMEOUT_SECS: u64 = 120;
/// In manual / Artisan software-PID mode the probe-stuck detector is
/// two-stage: the wire warning fires at `PROBE_STUCK_TIMEOUT_SECS`; the
/// emergency latch only after this many consecutive seconds of flat BT with
/// the heater on. A legitimately slow finish can hold BT < 1 °C for 2 min at
/// low duty, but 5 min of flat BT with heat applied is never a healthy roast
/// — the dead-probe backstop stays closed with worst-case exposure at 5 min,
/// still far under `MAX_ROAST_TIME_SECS`.
pub const PROBE_STUCK_MANUAL_LATCH_SECS: u64 = 300;
/// The detector disarms while the PID is legitimately REGULATING within
/// this many °C of the setpoint. A stable roast holds BT nearly flat by design (that is the PID's job), and on a cold ambient /
/// big drum the equilibrium duty can sit at high output
/// — without this margin a healthy steady-state
/// roast would trip a false "Probe stuck" emergency. The stuck-probe
/// signature is a flat BT FAR from the target the loop is chasing (a shorted
/// thermocouple reads ~0 °C against a 200 °C setpoint); near the target,
/// flat BT is expected control behaviour. Manual mode (`pid_enabled =
/// false`) has no regulation target, so it stays fully armed.
pub const PROBE_STUCK_TARGET_MARGIN_C: f32 = 5.0;
/// Manual-mode probe-stuck exemption: BT must be above this to count as a
/// plausible equilibrium hold (a shorted thermocouple reads near the cold junction).
pub const PROBE_STUCK_EQUILIBRIUM_MIN_BT_C: f32 = 60.0;
/// Manual-mode probe-stuck exemption: ET must have stayed within this band since
/// the BT anchor was set. A dead BT with a moving ET is a dead probe; both flat is equilibrium.
pub const PROBE_STUCK_ET_FLAT_C: f32 = 3.0;
/// Firmware-PID mode only (N4, re-audit 2026-10-05): the hot-equilibrium
/// exemption (BT and ET both flat, BT > 60 °C) is BOUNDED. With both probes
/// frozen hot nothing else can end the roast before the time budget (60 min
/// for a `PID;ON` session), so after this many seconds of exempt plateau with
/// the heater at or above `PROBE_STUCK_PID_PLATEAU_MIN_DUTY_PCT` the firmware
/// emits `ERR probe_stuck_warning` ...
pub const PROBE_STUCK_PID_PLATEAU_WARN_SECS: u64 = 300;
/// ... and after this many seconds it latches "Probe stuck". A real plateau
/// more than 5 °C below the setpoint at ≥ 50 % heater for 10 minutes means
/// the drum cannot reach the setpoint. Manual mode keeps the unbounded
/// exemption (operator present, R2).
pub const PROBE_STUCK_PID_PLATEAU_LATCH_SECS: u64 = 600;
/// Heater duty (%) from which the PID-mode plateau bound counts.
pub const PROBE_STUCK_PID_PLATEAU_MIN_DUTY_PCT: f32 = 50.0;
const _: () = assert!(PROBE_STUCK_PID_PLATEAU_WARN_SECS < PROBE_STUCK_PID_PLATEAU_LATCH_SECS);
const _: () = assert!((PROBE_STUCK_PID_PLATEAU_LATCH_SECS as u32) < MAX_ROAST_TIME_SECS);
/// Contract: max ms to wait for SSR current-sense confirmation before flagging `NotDetected`/`Error`.
pub const SSR_DETECTION_TIMEOUT_MS: u32 = 100;
/// Number of retry attempts to turn off the heater during emergency shutdown.
pub const EMERGENCY_HEATER_OFF_RETRIES: u8 = 3;
/// Number of retry attempts to force the fan to 100 % during emergency
/// shutdown / emergency stop.
///
/// Cooling gets the same retry discipline as heater cut-off: a failed fan
/// write with a hot bean mass is the exact "no fan = unsafe to continue"
/// condition.
pub const EMERGENCY_FAN_RETRIES: u8 = 3;

/// Contract: additive calibration offset (°C) applied to the BT probe reading.
pub const BT_THERMOCOUPLE_OFFSET: f32 = 0.0;
/// Contract: additive calibration offset (°C) applied to the ET probe reading.
pub const ET_THERMOCOUPLE_OFFSET: f32 = 0.0;

pub const DEFAULT_OUTPUT_INTERVAL_MS: u64 = 1000;
pub const MAX_CONSECUTIVE_SENSOR_ERRORS: u8 = 5;

/// Control loop is expected to feed the Task Watchdog at this cadence.
///
/// The cadence is `CONTROL_LOOP_TICK_MS` — one tick additionally waits
/// `MAX31856_CONVERSION_TIME_MS` for the sensor conversion on top of the
/// loop-timer period. The compile-time margin assertion below must bound the
/// REAL cadence, or a future change to the conversion time could reset the
/// chip every tick with nothing flagging it.
pub const WATCHDOG_FEED_INTERVAL_MS: u64 = CONTROL_LOOP_TICK_MS as u64;
/// HW RWDT stage-0 hold in RC_SLOW_CLK cycles, as programmed by
/// `safety::watchdog::init` (single source of truth — was a local literal).
pub const HW_WATCHDOG_STAGE0_CYCLES: u32 = 300_000;
/// RC slow clock frequency in Hz (ESP32-C3 internal ~136 kHz oscillator).
pub const RC_SLOW_CLK_HZ: u32 = 136_000;
/// Nominal RWDT stage-0 timeout in ms (no efuse `wdt_delay_sel` shift).
/// ≈ 300000 / 136000 s ≈ 2206 ms. The efuse shift (×2..×16) can only
/// SHORTEN the real timeout, so it is deliberately excluded from the margin
/// check — the assertion guards the longest case, which is the one that can
/// mask a runaway loop.
pub const HW_WATCHDOG_TIMEOUT_MS: u64 =
    HW_WATCHDOG_STAGE0_CYCLES as u64 * 1000 / RC_SLOW_CLK_HZ as u64;
const _: () = assert!(
    WATCHDOG_FEED_INTERVAL_MS * 2 < HW_WATCHDOG_TIMEOUT_MS,
    "the tick must leave >=2x margin before the RWDT resets the chip"
);
/// Contract: max ms a `LedcGuard` acquisition may spin before returning a timeout error.
pub const LEDC_GUARD_TIMEOUT_MS: u64 = 10;
/// Maximum idle time (ms) without any Artisan command before emergency shutdown.
/// During active roasting, Artisan sends periodic STATUS queries (~1s interval),
/// so 15s without any command indicates Artisan has crashed or disconnected.
pub const COMMS_IDLE_TIMEOUT_MS: u64 = 15000;

/// Roaster operating state reported in `SystemStatus` and surfaced to Artisan.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RoasterState {
    /// Idle: no roast in progress, heater and fan at rest.
    Idle,
    /// Preheating: ramping to target before a roast starts.
    Preheating,
    /// Heating: active roast, heater energised under control.
    Heating,
    /// Stable: temperature held near setpoint (PID regulating).
    Stable,
    /// Error: a fault/latch condition; all failures transition here.
    Error,
}

/// Serial commands parsed from the Artisan/TC4 wire protocol.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ArtisanCommand {
    /// `READ` — request a TC4-style temperature status line.
    ReadStatus,
    /// `STATUS`/`#` — request an extended status report.
    StatusReport,
    /// `START` — begin a roast (deliberate re-energize: clears a latched
    /// emergency/fault via `clear_emergency_explicit`).
    StartRoast,
    /// `PID;ON` (or `PID,ON`) — enable firmware PID. Unlike `START`, this
    /// NEVER clears a safety latch: while `fault_condition` is armed the
    /// command is rejected, so an automatic Artisan event (e.g. pidOnCHARGE)
    /// cannot re-energize the heater without an operator decision (H11).
    PidOn,
    /// `OT1` — set heater output directly (manual %, 0-100).
    SetHeater(u8),
    /// `OT2` — set fan output directly (manual %, 0-100).
    SetFan(u8),
    /// `OT2` with ramp flag — set fan speed with ramp enable.
    SetFanSpeed(u8, bool),
    /// `PID;OFF` (or `PID,OFF`) — terminate the roast AND clear a latched
    /// emergency/fault (operator recovery to `Idle`).
    Stop,
    /// `STOP` — operator emergency stop: cuts heat, forces fan 100 %, and
    /// arms the safety latch (recovery only via `PID;OFF`).
    EmergencyStop,
    /// Increment heater output one step.
    IncreaseHeater,
    /// Decrement heater output one step.
    DecreaseHeater,
    /// `CHAN;<code>` — Artisan's channel request. The value is not a plain
    /// polling rate: its last two digits select the CH3/CH4 mask, and the
    /// emitter keeps its own cadence. Recorded for observability only.
    Chan(u16),
    /// `UNITS` — select temperature display units.
    Units(bool),
    /// `FILT` — set the filtering/EMA coefficient Artisan requests.
    Filt(u8),
    /// `REG` — run a hardware regression/self-test sequence.
    RunRegression,
    /// `PID;P`/`PID;I`/`PID;D` — set PID gains.
    SetPidGain(f32, f32, f32),
    /// `SETTARGET`/`PID;SV` — set the control target temperature (°C).
    SetTargetTemp(f32),
    /// `PROFILE` — load a roast temperature profile.
    SetProfile,
    /// `DUMP` — dump the roast log/ring buffer.
    DumpLog,
    /// `PREHEAT` — ramp to a preheat target temperature (°C).
    Preheat(f32),
    /// `FANPROFILE` — load a fan speed profile.
    SetFanProfile,
    /// PID;CHAN — select the PID feedback channel.
    SetPidChannel(u8), // PID;CHAN;2 — 1=ET, 2=BT (default)
    /// PID;CT — set the PID cycle time in ms.
    SetPidCycleTime(u32), // PID;CT;1000 — cycle time in ms
    /// PID;LIMIT — set PID output min/max bounds (%).
    SetPidOutputLimits(f32, f32), // PID;LIMIT;0;100 — min/max output %
    /// STREAM;ON/OFF — enable or disable the spontaneous `#` telemetry stream.
    SetStreaming(bool), // STREAM;ON / STREAM;OFF
    /// `CHARGE` / `CHARGE;<grams>` — bean charge marker sent by Artisan's
    /// CHARGE event button (DIFF E1). Pure marker: never changes heater or
    /// fan. `None` when no (or a zero) batch weight was given.
    Charge(Option<u16>),
    /// `DROP` — bean drop marker sent by Artisan's DROP event button (DIFF E1).
    /// Pure marker: ends RoR-follow and re-arms charge detection for the next
    /// batch; never changes heater or fan.
    Drop,
    /// `RORPROFILE;t,ror;...` — load a rate-of-rise profile (DIFF E3). The
    /// payload is staged in the parser FIFO, like `PROFILE`.
    SetRorProfile,
    /// `RORPROFILE;OFF` — unload the RoR profile and stop RoR-follow (DIFF E3).
    ClearRorProfile,
    /// `TUNE;...` — step-test PID autotune (DIFF E4).
    Tune(TuneCommand),
    /// `SIM;...` — synthetic-source control (only with `simulated-sensors`).
    Sim(SimCommand),
}

/// Sub-commands of the `SIM` simulation-control command.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SimCommand {
    /// `SIM;STATUS` — report plant/probe state.
    Status,
    /// `SIM;RESET` — reset the synthetic source and clear injected faults.
    Reset,
    /// `SIM;FAULT;<bean_mask>;<env_mask>` — inject MAX31856 fault bits.
    Fault { bean: u8, env: u8 },
    /// `SIM;CHARGE;<drop_c>` — cold-bean charge into the thermal plant.
    Charge(f32),
    /// `SIM;TEMP;<bt>;<et>` — hard temperature override.
    Temp { bean: f32, env: f32 },
    /// `SIM;TEMP;OFF` — clear the temperature override.
    ClearTemp,
    /// `SIM;FREEZE;ON|OFF` — freeze/unfreeze evolution.
    Freeze(bool),
}

/// Sub-commands of `TUNE` (DIFF E4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TuneCommand {
    /// `TUNE;<step%>` — start a step test `step` % above the current manual
    /// heater duty.
    Start(u8),
    /// `TUNE;ABORT` — stop a running test (heater returns to the manual value).
    Abort,
    /// `TUNE;UNLOCK` — accept `PID;T` gains from Artisan again.
    Unlock,
    /// `TUNE;STATUS` — report the last result (`#TUNE ...` line).
    Status,
}

pub const MAX_PROFILE_SETPOINTS: usize = 16;

/// Highest RoR (°C/min) a profile point may request. Stays well below the
/// soft RoR safety guard (`MAX_BT_RATE_OF_RISE` = 0.75 °C/s = 45 °C/min).
pub const ROR_PROFILE_MAX_C_PER_MIN: f32 = 30.0;
/// Lowest RoR (°C/min) a profile point may request (X1, audit 2026-10-06).
/// While RoR-follow ramps, the probe-stuck detector is armed and expects BT
/// to move more than `PROBE_STUCK_VARIATION_C` (1 °C) within
/// `PROBE_STUCK_TIMEOUT_SECS` (120 s); 1 °C/min gives 2 °C in that window.
/// A flatter "ramp" is a stalled roast, not a profile.
pub const ROR_PROFILE_MIN_C_PER_MIN: f32 = 1.0;
const _: () = assert!(
    ROR_PROFILE_MIN_C_PER_MIN * (PROBE_STUCK_TIMEOUT_SECS as f32) / 60.0
        >= 2.0 * PROBE_STUCK_VARIATION_C
);
/// One RoR profile point: `ror_c_per_min` at `time_secs` after the charge.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RorPoint {
    pub time_secs: u32,
    pub ror_c_per_min: f32,
}

/// Piecewise-linear RoR profile (°C/min against seconds since charge).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RorProfile {
    pub points: heapless::Vec<RorPoint, MAX_PROFILE_SETPOINTS>,
}

impl RorProfile {
    /// Empty profile.
    pub fn new() -> Self {
        Self {
            points: heapless::Vec::new(),
        }
    }

    /// Reject empty profiles, non-finite or out-of-range RoR values, and
    /// times that are not strictly increasing.
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.points.is_empty() {
            return Err("ror_profile_empty");
        }
        let mut prev_time: Option<u32> = None;
        for p in self.points.iter() {
            if !p.ror_c_per_min.is_finite()
                || p.ror_c_per_min < ROR_PROFILE_MIN_C_PER_MIN
                || p.ror_c_per_min > ROR_PROFILE_MAX_C_PER_MIN
            {
                return Err("ror_profile_value_out_of_range");
            }
            if let Some(t) = prev_time {
                if p.time_secs <= t {
                    return Err("ror_profile_time_not_increasing");
                }
            }
            prev_time = Some(p.time_secs);
        }
        Ok(())
    }

    /// RoR (°C/min) at `elapsed_secs`, linearly interpolated. Holds the first
    /// value before the first point and the last value after the last one.
    /// Returns 0.0 for an empty profile or a non-finite/negative input.
    pub fn ror_at(&self, elapsed_secs: f32) -> f32 {
        let Some(first) = self.points.first() else {
            return 0.0;
        };
        if !elapsed_secs.is_finite() || elapsed_secs <= first.time_secs as f32 {
            return first.ror_c_per_min;
        }
        for pair in self.points.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            let (ta, tb) = (a.time_secs as f32, b.time_secs as f32);
            if elapsed_secs <= tb {
                let frac = (elapsed_secs - ta) / (tb - ta);
                return a.ror_c_per_min + (b.ror_c_per_min - a.ror_c_per_min) * frac;
            }
        }
        self.points.last().map(|p| p.ror_c_per_min).unwrap_or(0.0)
    }
}
// BUG-2d-2 (audit 2026-10-04): there is NO per-tick command budget —
// `drain_commands` (application/tasks.rs) processes the whole
// `ARTISAN_CMD_CHANNEL_SIZE` channel every tick. The deleted
// `MAX_COMMANDS_PER_TICK` constant described a mechanism that never
// existed; do not reintroduce it without pairing it with a real loop bound.
// The threshold is probe-attainable: the real sampling window is
// `CHARGE_HISTORY_CAPACITY × CHARGE_SAMPLE_TICK_DIV × CONTROL_LOOP_TICK_MS`
// ≈ 3.1 s, so 6.0 °C fires on a ≥ ~1.9 °C/s drop — comfortably inside the
// physical 2–3 °C/s charge signature with margin for a sluggish first charge.
pub const CHARGE_DROP_THRESHOLD_C: f32 = 6.0;
/// Intended charge-detection window in seconds. The bean-drop detector
/// samples `bt_charge_history` (Deque<`CHARGE_HISTORY_CAPACITY`>) once every `CHARGE_SAMPLE_TICK_DIV` control ticks (real cadence
/// `CONTROL_LOOP_TICK_MS`/tick), so the deque spans
/// `CHARGE_HISTORY_CAPACITY × CHARGE_SAMPLE_TICK_DIV × CONTROL_LOOP_TICK_MS`.
/// A >`CHARGE_DROP_THRESHOLD_C` °C BT drop in 3 s is the physical signature
/// of bean charge.
pub const CHARGE_DETECTION_WINDOW_S: u32 = 3;
/// Number of BT samples the charge-history deque holds. Forms half of the
/// `CHARGE_DETECTION_WINDOW_S` expression (see `CHARGE_SAMPLE_TICK_DIV`).
pub const CHARGE_HISTORY_CAPACITY: u32 = 10;
/// Control-loop period in milliseconds — the cadence of the `Timer::after`
/// in `control_loop_task`. NOT the full tick time: one tick additionally
/// waits `MAX31856_CONVERSION_TIME_MS` for the sensor conversion, so the
/// real cadence is `CONTROL_LOOP_TICK_MS`. This constant is deliberately
/// split from `CONTROL_LOOP_TICK_MS` so charge-window math uses the real
/// cadence (see `CHARGE_SAMPLE_TICK_DIV`).
pub const CONTROL_LOOP_PERIOD_MS: u32 = 100;
/// Real embedded control-loop cadence in milliseconds: the sensor
/// conversion wait (210 ms, `MAX31856_CONVERSION_TIME_MS`) plus the 100 ms
/// post-tick timer (`CONTROL_LOOP_PERIOD_MS`) plus small overhead (command
/// drain, telemetry emit) ≈ 310–330 ms.
/// The charge-window derivation must use this tick cadence, not
/// `CONTROL_LOOP_PERIOD_MS` (100 ms): with `CHARGE_SAMPLE_TICK_DIV = 3` the
/// deque would otherwise span 10 × 3 × 330 ms ≈ 9.9 s instead of the
/// intended 3 s — a real TC4 charge drop (2–3 °C/s) diluted over the window,
/// so `#CHARGE` could never fire.
pub const CONTROL_LOOP_TICK_MS: u32 = CONTROL_LOOP_PERIOD_MS + MAX31856_CONVERSION_TIME_MS as u32;
/// Number of control ticks between charge-history samples. DERIVED from
/// `CHARGE_DETECTION_WINDOW_S` so the window is a single source of truth — `WINDOW_S × 1000 ms/s = CAP × TICK_DIV × TICK_MS`,
/// hence `TICK_DIV = WINDOW_S × 1000 / (CAP × TICK_MS)`, floored at 1.
/// With (3, 10, 310) the result is `3000 / 3100 → 0 → 1` (a ≈ 3.1 s window
/// spanned by 10 samples taken once per tick ≈ 330 ms apart). Changing the
/// window without re-deriving the divisor no longer silently leaves the
/// deque sampling at the wrong cadence.
pub const CHARGE_SAMPLE_TICK_DIV: u8 = {
    let div = (CHARGE_DETECTION_WINDOW_S * 1000) / (CHARGE_HISTORY_CAPACITY * CONTROL_LOOP_TICK_MS);
    if div == 0 {
        1
    } else {
        div as u8
    }
};

/// Maximum allowed roast duration in seconds (30 minutes).
/// If exceeded during an active roast, emergency shutdown is triggered.
/// This is a safety backstop — Artisan normally controls roast duration via STOP.
///
/// The budget anchors to `START`/`PROFILE` (`profile_start_time`). A manual
/// (OT1-driven, no `START`) heat session — preheat plus back-to-back batches —
/// is capped separately by `MAX_MANUAL_HEAT_SESSION_SECS` (H2): a drum needs
/// 15–30 min of preheat, which must not consume the roast budget.
pub const MAX_ROAST_TIME_SECS: u32 = 1800;

/// Maximum allowed manual heat-session duration in seconds (90 minutes).
/// Covers preheat + roast + back-to-back batches without a `START` anchor.
/// Against a runaway heater the comms-idle (15 s), overtemp (260 °C) and
/// probe-stuck backstops stay armed — this cap is only the outer time box.
pub const MAX_MANUAL_HEAT_SESSION_SECS: u32 = 5400;
/// Time cap (s) for a `PID;ON` session BEFORE the bean charge is detected
/// (drum preheat under the firmware PID). After the charge the normal
/// `MAX_ROAST_TIME_SECS` applies, anchored to the charge (F-C2).
pub const MAX_PID_UNCHARGED_SESSION_SECS: u32 = 3600;
const _: () = assert!(MAX_PID_UNCHARGED_SESSION_SECS > MAX_ROAST_TIME_SECS);

pub const PREHEAT_HOLD_TOLERANCE_C: f32 = 2.0;

/// Lower bound of the valid control-target range (°C).
/// Named constant for the applied range (see `is_valid_target_temp`).
pub const MIN_TARGET_TEMP: f32 = 50.0;
/// Upper bound of the valid control-target range (°C) — derived from
/// `MAX_TEMP` so editing the documented limit changes what
/// SETTARGET/PREHEAT/PROFILE accept.
pub const MAX_TARGET_TEMP: f32 = MAX_TEMP;

/// Returns true if the given temperature is a valid control target.
/// Uses `MIN_TARGET_TEMP..=MAX_TARGET_TEMP` (50..=300°C) as the operational
/// range to match parser constraints (PROFILE, SETTARGET, PREHEAT all
/// require 50-300°C).
/// Note: This does NOT clamp to a safe ceiling — the safety layer
/// (OVERTEMP_THRESHOLD) handles emergency cutoff above 260°C. Artisan users
/// may intentionally target above 250°C for dark roasts.
pub fn is_valid_target_temp(temp: f32) -> bool {
    temp.is_finite() && (MIN_TARGET_TEMP..=MAX_TARGET_TEMP).contains(&temp)
}

/// A single setpoint in a roast profile: at time_secs → target temperature °C.
#[derive(Debug, Clone, Copy)]
pub struct ProfileSetpoint {
    pub time_secs: u32,
    pub temperature: f32,
}

/// Fan profile setpoint: at time_secs → fan speed %. Same format as temperature profile.
#[derive(Debug, Clone, Copy)]
pub struct FanSetpoint {
    pub time_secs: u32,
    pub fan_speed: u8,
}

/// Fan speed profile received from Artisan as a sequence of time→% setpoints.
pub struct FanProfile {
    pub setpoints: heapless::Vec<FanSetpoint, MAX_PROFILE_SETPOINTS>,
}

impl Default for FanProfile {
    fn default() -> Self {
        Self::new()
    }
}

impl FanProfile {
    pub fn new() -> Self {
        Self {
            setpoints: heapless::Vec::new(),
        }
    }
    pub fn target_at(&self, elapsed_secs: u32) -> Option<u8> {
        if self.setpoints.is_empty() {
            return None;
        }
        if elapsed_secs <= self.setpoints[0].time_secs {
            return Some(self.setpoints[0].fan_speed);
        }
        for i in 1..self.setpoints.len() {
            let prev = self.setpoints[i - 1];
            let curr = self.setpoints[i];
            if elapsed_secs <= curr.time_secs {
                let range = curr.time_secs - prev.time_secs;
                if range == 0 {
                    return Some(curr.fan_speed);
                }
                let frac = (elapsed_secs - prev.time_secs) as f32 / range as f32;
                let interp =
                    prev.fan_speed as f32 + (curr.fan_speed as f32 - prev.fan_speed as f32) * frac;
                return Some((interp + 0.5).clamp(0.0, 100.0) as u8);
            }
        }
        Some(self.setpoints[self.setpoints.len() - 1].fan_speed)
    }
}

/// Roast profile received from Artisan as a sequence of time-temperature setpoints.
/// Artisan sends: `PROFILE;0,50;120,150;300,200;480,225` meaning
/// at 0s→50°C, 120s→150°C, 300s→200°C, 480s→225°C.
/// The firmware interpolates linearly between setpoints during the roast.
pub struct RoastProfile {
    pub setpoints: heapless::Vec<ProfileSetpoint, MAX_PROFILE_SETPOINTS>,
}

impl Default for RoastProfile {
    fn default() -> Self {
        Self::new()
    }
}

impl RoastProfile {
    pub fn new() -> Self {
        Self {
            setpoints: heapless::Vec::new(),
        }
    }

    /// Compute target temperature at elapsed_secs using linear interpolation.
    /// Returns None if profile is empty.
    pub fn target_at(&self, elapsed_secs: u32) -> Option<f32> {
        if self.setpoints.is_empty() {
            return None;
        }
        // Before first setpoint: return first setpoint temp
        if elapsed_secs <= self.setpoints[0].time_secs {
            return Some(self.setpoints[0].temperature);
        }
        // Find bracketing setpoints
        for i in 1..self.setpoints.len() {
            let prev = self.setpoints[i - 1];
            let curr = self.setpoints[i];
            if elapsed_secs <= curr.time_secs {
                let range = curr.time_secs - prev.time_secs;
                if range == 0 {
                    return Some(curr.temperature);
                }
                let frac = (elapsed_secs - prev.time_secs) as f32 / range as f32;
                return Some(prev.temperature + (curr.temperature - prev.temperature) * frac);
            }
        }
        // After last setpoint: hold at final temperature
        Some(self.setpoints[self.setpoints.len() - 1].temperature)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── Fan profile interpolation ──────────────

    fn make_fan_profile(pairs: &[(u32, u8)]) -> FanProfile {
        let mut p = FanProfile::new();
        for &(t, s) in pairs {
            p.setpoints
                .push(FanSetpoint {
                    time_secs: t,
                    fan_speed: s,
                })
                .unwrap();
        }
        p
    }

    #[test]
    fn fan_profile_empty_returns_none() {
        let p = FanProfile::new();
        assert_eq!(p.target_at(0), None);
        assert_eq!(p.target_at(100), None);
    }

    #[test]
    fn fan_profile_before_first() {
        let p = make_fan_profile(&[(10, 30), (20, 80)]);
        assert_eq!(p.target_at(0), Some(30));
        assert_eq!(p.target_at(5), Some(30));
    }

    #[test]
    fn fan_profile_exact_setpoint() {
        let p = make_fan_profile(&[(0, 20), (60, 60), (120, 100)]);
        assert_eq!(p.target_at(0), Some(20));
        assert_eq!(p.target_at(60), Some(60));
        assert_eq!(p.target_at(120), Some(100));
    }

    #[test]
    fn fan_profile_interpolation_midpoint() {
        let p = make_fan_profile(&[(0, 0), (100, 100)]);
        assert_eq!(p.target_at(50), Some(50));
    }

    #[test]
    fn fan_profile_after_last_holds() {
        let p = make_fan_profile(&[(0, 20), (30, 80)]);
        assert_eq!(p.target_at(60), Some(80));
        assert_eq!(p.target_at(999), Some(80));
    }

    #[test]
    fn fan_profile_single_setpoint() {
        let p = make_fan_profile(&[(0, 50)]);
        assert_eq!(p.target_at(0), Some(50));
        assert_eq!(p.target_at(100), Some(50));
    }

    #[test]
    fn fan_profile_max_setpoints() {
        let mut p = FanProfile::new();
        for i in 0..MAX_PROFILE_SETPOINTS {
            p.setpoints
                .push(FanSetpoint {
                    time_secs: i as u32 * 10,
                    fan_speed: i as u8 * 6,
                })
                .unwrap();
        }
        assert_eq!(p.setpoints.len(), MAX_PROFILE_SETPOINTS);
        assert_eq!(p.target_at(0), Some(0));
        assert_eq!(
            p.target_at((MAX_PROFILE_SETPOINTS - 1) as u32 * 10),
            Some((MAX_PROFILE_SETPOINTS - 1) as u8 * 6)
        );
    }

    // ── RoastProfile interpolation ──────────────

    fn make_roast_profile(pairs: &[(u32, f32)]) -> RoastProfile {
        let mut p = RoastProfile::new();
        for &(t, temp) in pairs {
            p.setpoints
                .push(ProfileSetpoint {
                    time_secs: t,
                    temperature: temp,
                })
                .unwrap();
        }
        p
    }

    #[test]
    fn roast_profile_empty_returns_none() {
        let p = RoastProfile::new();
        assert_eq!(p.target_at(0), None);
        assert_eq!(p.target_at(100), None);
    }

    #[test]
    fn roast_profile_before_first_returns_first() {
        let p = make_roast_profile(&[(10, 150.0), (120, 200.0)]);
        assert_eq!(p.target_at(0), Some(150.0));
        assert_eq!(p.target_at(5), Some(150.0));
    }

    #[test]
    fn roast_profile_exact_setpoint() {
        let p = make_roast_profile(&[(0, 25.0), (120, 150.0), (300, 200.0)]);
        assert_eq!(p.target_at(0), Some(25.0));
        assert_eq!(p.target_at(120), Some(150.0));
        assert_eq!(p.target_at(300), Some(200.0));
    }

    #[test]
    fn roast_profile_interpolation_midpoint() {
        // (0s, 0°C) → (120s, 120°C): at 60s → 60°C
        let p = make_roast_profile(&[(0, 0.0), (120, 120.0)]);
        assert_eq!(p.target_at(60), Some(60.0));
    }

    #[test]
    fn roast_profile_interpolation_median() {
        // (120s, 150°C) → (300s, 200°C): at 210s → 175°C
        let p = make_roast_profile(&[(120, 150.0), (300, 200.0)]);
        let expected = 150.0 + (200.0 - 150.0) * (210.0 - 120.0) / (300.0 - 120.0);
        assert_eq!(p.target_at(210), Some(expected));
    }

    #[test]
    fn roast_profile_after_last_holds() {
        let p = make_roast_profile(&[(0, 20.0), (120, 200.0)]);
        assert_eq!(p.target_at(200), Some(200.0));
        assert_eq!(p.target_at(999), Some(200.0));
    }

    #[test]
    fn roast_profile_single_setpoint() {
        let p = make_roast_profile(&[(0, 200.0)]);
        assert_eq!(p.target_at(0), Some(200.0));
        assert_eq!(p.target_at(100), Some(200.0));
    }

    #[test]
    fn roast_profile_zero_interval_skips_division() {
        // Two setpoints at same time: interpolation skips division-by-zero
        let p = make_roast_profile(&[(0, 0.0), (0, 100.0)]);
        let result = p.target_at(0);
        assert!(result.is_some());
        // At exact first-setpoint time, returns first setpoint's temp
        assert_eq!(result, Some(0.0));
    }

    // ── is_valid_target_temp ────────────────────

    #[test]
    fn valid_target_temp_returns_true() {
        // Range is 50-300°C to match parser constraints
        assert!(is_valid_target_temp(50.0));
        assert!(is_valid_target_temp(200.0));
        assert!(is_valid_target_temp(300.0));
    }

    #[test]
    fn valid_target_temp_out_of_range_returns_false() {
        assert!(!is_valid_target_temp(49.9));
        assert!(!is_valid_target_temp(300.1));
    }

    #[test]
    fn valid_target_temp_nan_returns_false() {
        assert!(!is_valid_target_temp(f32::NAN));
    }

    #[test]
    fn valid_target_temp_infinite_returns_false() {
        assert!(!is_valid_target_temp(f32::INFINITY));
        assert!(!is_valid_target_temp(f32::NEG_INFINITY));
    }

    // ── TemperatureSettings ─────────────────────

    #[test]
    fn temperature_settings_default_is_celsius() {
        let ts = TemperatureSettings::new();
        assert_eq!(ts.get_scale(), TemperatureScale::Celsius);
        assert!(!ts.is_fahrenheit());
    }

    #[test]
    fn temperature_settings_set_scale() {
        let mut ts = TemperatureSettings::new();
        ts.set_scale(TemperatureScale::Fahrenheit);
        assert_eq!(ts.get_scale(), TemperatureScale::Fahrenheit);
        assert!(ts.is_fahrenheit());
    }

    #[test]
    fn temperature_settings_celsius_conversion() {
        let ts = TemperatureSettings::new();
        assert_eq!(ts.convert_to_display(100.0), 100.0);
        assert_eq!(ts.convert_to_display(0.0), 0.0);
        assert_eq!(ts.convert_to_display(-40.0), -40.0);
    }

    #[test]
    fn temperature_settings_fahrenheit_conversion() {
        let mut ts = TemperatureSettings::new();
        ts.set_scale(TemperatureScale::Fahrenheit);
        assert_eq!(ts.convert_to_display(0.0), 32.0);
        assert_eq!(ts.convert_to_display(100.0), 212.0);
        assert_eq!(ts.convert_to_display(-40.0), -40.0);
    }

    // ── SystemStatus default ────────────────────

    #[test]
    fn system_status_default_values() {
        let s = SystemStatus::default();
        assert_eq!(s.state, RoasterState::Idle);
        assert_eq!(s.bean_temp, 0.0);
        assert_eq!(s.env_temp, 0.0);
        assert_eq!(s.target_temp, DEFAULT_TARGET_TEMP);
        assert!(!s.pid_enabled);
        assert!(!s.artisan_control);
        assert!(!s.fault_condition);
        assert_eq!(s.ssr_hardware_status, SsrHardwareStatus::NotDetected);
        assert!(s.watchdog_feed_ok);
        assert_eq!(s.pid_channel, 2);
        assert_eq!(s.pid_cycle_time_ms, PID_SAMPLE_TIME_MS);
        assert_eq!(s.pid_output_min, 0.0);
        assert_eq!(s.pid_output_max, 100.0);
    }

    // ── Safety thresholds ───────────────────────

    #[test]
    fn safety_thresholds_are_sane() {
        const _: () = {
            assert!(OVERTEMP_THRESHOLD <= MAX_TEMP);
            assert!(MAX_TEMP > DEFAULT_TARGET_TEMP);
            assert!(MAX_TARGET_TEMP == MAX_TEMP);
            assert!(MIN_TARGET_TEMP < MAX_TARGET_TEMP);
            assert!(MAX_BT_RATE_OF_RISE > 0.0);
            assert!(MAX_ROAST_TIME_SECS > 0);
            assert!(MAX_MANUAL_HEAT_SESSION_SECS > MAX_ROAST_TIME_SECS);
        };
        // The feed interval and the HW timeout are the real values (tick
        // cadence vs programmed RWDT hold), so this assertion can actually
        // fail — a tick longer than half the RWDT timeout would reset the
        // chip before the loop re-feeds it.
        const {
            assert!(WATCHDOG_FEED_INTERVAL_MS * 2 < HW_WATCHDOG_TIMEOUT_MS);
        }
    }
}

/// Internal control commands dispatched to `RoasterControl` (from Artisan or host).
#[derive(Debug, Clone, Copy)]
pub enum RoasterCommand {
    /// Begin a roast at the given target temperature (°C).
    StartRoast(f32),
    /// Stop the active roast (internal equivalent of STOP).
    StopRoast,
    /// Set the control target temperature (°C).
    SetTemperature(f32),
    /// Internal emergency stop.
    EmergencyStop,
    /// Reset the controller to idle.
    Reset,
    /// Set heater output manually (%).
    SetHeaterManual(u8),
    /// Set fan output manually (%).
    SetFanManual(u8),
    /// Emergency stop triggered by Artisan disconnect/idle timeout.
    ArtisanEmergencyStop,
    /// Increment heater output one step.
    IncreaseHeater,
    /// Decrement heater output one step.
    DecreaseHeater,
    /// Set display units (true = °F, false = °C).
    SetUnits(bool), // true = Fahrenheit, false = Celsius
}

/// Detected availability of the SSR heater hardware (current-sense circuit).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum SsrHardwareStatus {
    /// SSR present and available to energise.
    Available,
    #[default]
    /// SSR not detected at boot (no current-sense signal).
    NotDetected,
    /// SSR in an error/unavailable state.
    Error,
}

/// Temperature scale preference for Artisan protocol
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum TemperatureScale {
    #[default]
    Celsius,
    Fahrenheit,
}

/// Temperature settings storage
/// Tracks temperature scale preference without applying conversion
#[derive(Debug, Clone, Copy, Default)]
pub struct TemperatureSettings {
    scale: TemperatureScale,
}

impl TemperatureSettings {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get_scale(&self) -> TemperatureScale {
        self.scale
    }

    pub fn set_scale(&mut self, scale: TemperatureScale) {
        self.scale = scale;
    }

    /// Check if scale is Fahrenheit
    pub fn is_fahrenheit(&self) -> bool {
        matches!(self.scale, TemperatureScale::Fahrenheit)
    }

    /// Convert temperature from Celsius to display units.
    /// If scale is Fahrenheit: °F = °C × 9.0/5.0 + 32.0
    /// If scale is Celsius: return temp_c unchanged
    pub fn convert_to_display(&self, temp_c: f32) -> f32 {
        match self.scale {
            TemperatureScale::Fahrenheit => temp_c * 9.0 / 5.0 + 32.0,
            TemperatureScale::Celsius => temp_c,
        }
    }

    /// Convert temperature from display units to Celsius (project-internal SI).
    /// If scale is Fahrenheit: °C = (°F − 32) × 5/9
    /// If scale is Celsius: return temp unchanged
    ///
    /// Used when receiving a setpoint over the serial protocol from Artisan:
    /// Artisan reports the setpoint in its own display units, so when it is in
    /// °F mode the firmware must convert the value to °C *before* validating
    /// and storing it as `target_temp`.
    pub fn convert_from_display(&self, temp: f32) -> f32 {
        match self.scale {
            TemperatureScale::Fahrenheit => (temp - 32.0) * 5.0 / 9.0,
            TemperatureScale::Celsius => temp,
        }
    }
}

/// Current roast state and instrumentation telemetry.
///
/// **Future consideration**: Split into `CoreRoastStatus` (state, temps, outputs —
/// needed every tick) and `InstrumentationSnapshot` (watchdog, PID internals,
/// latency metrics — polled on demand) to reduce stack pressure in the control loop.
#[derive(Debug, Clone, Copy)]
pub struct SystemStatus {
    pub state: RoasterState,
    pub bean_temp: f32,
    pub env_temp: f32,
    pub ambient_temp: f32,
    pub target_temp: f32,
    pub ssr_output: f32,
    pub fan_output: f32,
    pub pid_enabled: bool,
    pub artisan_control: bool,
    pub fault_condition: bool,
    pub ssr_hardware_status: SsrHardwareStatus,
    /// Last commanded-vs-actual SSR duty delta, in raw LEDC ticks.
    pub ssr_last_duty_delta_ticks: i16,
    pub ssr_retry_count: u8,
    /// Absolute ms (system clock) until which the SSR cycle guard blocks updates.
    pub ssr_cycle_guard_busy_until_ms: u64,
    pub watchdog_feed_ok: bool,
    pub watchdog_last_failure: Option<&'static str>,
    pub watchdog_consecutive_failures: u8,
    pub ledc_guard_timeouts: u16,
    /// True while the over-temperature regression run is executing.
    pub overtemp_regression_active: bool,
    /// PID process value (measured temperature, °C).
    pub pv: f32,
    /// PID manipulated value (computed output, %).
    pub mv: f32,
    /// PID integrator accumulator value.
    pub integrator_value: f32,
    /// PID derivative term rate.
    pub derivative_rate: f32,
    /// True when the PID output is clamped at a limit.
    pub saturation_active: bool,
    /// True when the integrator is anti-windup clamped.
    pub integrator_clamped: bool,
    /// True when a usable derivative term is available.
    pub derivative_available: bool,
    /// Last measured Artisan command-processing latency, in microseconds.
    pub command_latency_us: u32,
    /// Worst observed Artisan command-processing latency, in microseconds.
    pub max_command_latency_us: u32,
    pub temperature_settings: TemperatureSettings,
    /// True once a bean-charge (`#CHARGE`) drop has been detected this roast.
    pub charge_detected: bool,
    pub pid_channel: u8,        // 1=ET, 2=BT, default=2
    pub pid_cycle_time_ms: u32, // default=100 (PID_SAMPLE_TIME_MS)
    pub pid_output_min: f32,    // default=0.0
    pub pid_output_max: f32,    // default=100.0
    /// Millis-since-boot timestamp of the last received Artisan command.
    /// Used by the comms idle timeout safety check. 0 = no command yet.
    pub last_command_received_at_ms: u64,
    /// Raw `CHAN;<code>` argument recorded by `handle_chan`. This is not a
    /// plain polling rate: the last two digits are the CH3/CH4 mask requested
    /// by Artisan, and the emitter ignores the rate (it keeps its own 1 Hz
    /// cadence). Kept verbatim for observability and for `read_extra_channels`.
    pub chan_request_code: u16,
    /// Artisan `FILT` filter request, recorded by `handle_filt`. The
    /// firmware applies its own internal EMA alpha; the host's request is
    /// preserved for observability.
    pub requested_filter: u8,
}

impl Default for SystemStatus {
    fn default() -> Self {
        Self {
            state: RoasterState::Idle,
            bean_temp: 0.0,
            env_temp: 0.0,
            ambient_temp: 0.0,
            target_temp: DEFAULT_TARGET_TEMP,
            ssr_output: 0.0,
            fan_output: 0.0,
            pid_enabled: false,
            artisan_control: false,
            fault_condition: false,
            ssr_hardware_status: SsrHardwareStatus::NotDetected,
            ssr_last_duty_delta_ticks: 0,
            ssr_retry_count: 0,
            ssr_cycle_guard_busy_until_ms: 0,
            watchdog_feed_ok: true,
            watchdog_last_failure: None,
            watchdog_consecutive_failures: 0,
            ledc_guard_timeouts: 0,
            overtemp_regression_active: false,
            pv: 0.0,
            mv: 0.0,
            integrator_value: 0.0,
            derivative_rate: 0.0,
            saturation_active: false,
            integrator_clamped: false,
            derivative_available: false,
            command_latency_us: 0,
            max_command_latency_us: 0,
            temperature_settings: TemperatureSettings::new(),
            charge_detected: false,
            pid_channel: 2,
            pid_cycle_time_ms: PID_SAMPLE_TIME_MS,
            pid_output_min: 0.0,
            pid_output_max: 100.0,
            last_command_received_at_ms: 0,
            chan_request_code: 0,
            requested_filter: 0,
        }
    }
}
