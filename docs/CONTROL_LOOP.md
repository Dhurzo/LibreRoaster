# Control Loop and Event Management

This document owns tick-level behavior: the order of stages inside a control-loop tick, how
commands and telemetry move through the system, and how the control state machine reacts. The
task graph and ownership model live in [`ARCHITECTURE.md`](ARCHITECTURE.md); normative control
rules live in [`CONTROL_CORE.md`](CONTROL_CORE.md); hazard evidence lives in
[`SAFETY_CASE.md`](SAFETY_CASE.md); wire grammar lives in [`PROTOCOL.md`](PROTOCOL.md).

---

## 1. Overview

The firmware runs on a **single‑thread cooperative model** (Embassy executor on ESP32‑C3 single‑core). The "heartbeat" is the `control_loop_task`, which executes a tick every ~310‑330 ms (100 ms nominal timer + 210 ms MAX31856 conversion wait).

```
┌─────────────────────────────────────────────────────────────────┐
│                    CONTROL_LOOP_TASK                            │
│  ┌──────────────┐ ┌──────────────┐ ┌──────────────┐            │
│  │ Drain Cmds   │ │ Read Sensors │ │ Update Ctrl  │  ...       │
│  │ (0ms)        │ │ (210ms await)│ │ (1‑2ms)      │            │
│  └──────────────┘ └──────────────┘ └──────────────┘            │
│         │               │               │                        │
│         ▼               ▼               ▼                        │
│  artisan_channel  MAX31856×2      RoasterControl                │
│  (MPSC cap=16)    (async SPI)     (async Mutex)        │
└─────────────────────────────────────────────────────────────────┘
         │               │               │
         ▼               ▼               ▼
    output_channel  SystemStatus    Actuators (SSR/Fan)
    (MPSC cap=16)   (snapshot)      (LEDC HW)
         │
         ▼
   dual_output_task (5ms) → USB/UART → Artisan PC
```

---

## 2. Control Loop Task

**File:** `src/application/tasks.rs` — `control_loop_task()`

```rust
#[embassy_executor::task]
pub async fn control_loop_task() {
    let mut tick_state = TickState::new();
    let output_channel = ServiceContainer::get_output_channel();

    loop {
        control_loop_tick(&mut tick_state, output_channel).await;
        Timer::after(Duration::from_millis(CONTROL_LOOP_PERIOD_MS)).await; // 100 ms
    }
}
```

**Real cadence:** ~310‑330 ms (the `Timer::after(100 ms)` is re‑armed at the end; sensor reading blocks ~210 ms in `await`).

---

## 3. Tick Stages (`control_loop_tick`)

`control_loop_tick()` — executed **sequentially** within the same tick.

| # | Stage | Function | Approx. time | Description |
|---|-------|----------|--------------|-------------|
| 1 | **Read Sensors** | `read_sensors()` | **~210 ms** | Reads both MAX31856 in parallel (async), fault debounce 5 ticks, updates `SystemStatus` |
| 2 | **Drain Commands** | `drain_commands()` | ~0 ms | Empties `artisan_channel`, runs `RoasterControl::process_artisan_command()` against the fresh sample |
| 3 | **Control Update** | `update_control_stage()` | ~1‑2 ms | Calls `RoasterControl::update_control()` — safety, PID/manual, SSR, fan, charge detection |
| 4 | **LEDC Guard** | `log_ledc_stage()` | ~0 ms | Logs zero‑cross guard timeouts |
| 5 | **Watchdog Feed** | `feed_watchdog_stage()` | ~0 ms | Feeds RTC WDT + BT heartbeat; 2 consecutive failures = emergency |
| 6 | **Telemetry** | `emit_telemetry_stage()` | ~1 ms | Continuous `#` stream @1 Hz + `#DUMP` ring‑buffer drain (4 rows/tick) |
| 7 | **Status LED** | `update_status_led_stage()` | ~0 ms | Pattern based on `RoasterState` + `fault_condition` (riscv32 only) |
| 8 | **Finalize Tick** | `finalize_tick()` | ~0 ms | Clears the stage tracker; logs tick elapsed / guard / watchdog summary (debug) |

> Sensors are sampled **before** commands are drained. A `READ` answered in
> the same tick therefore carries the current sample, not the previous tick's
> ~0.3 s-old state, and a re-energizing command is evaluated against a
> just-latched over-temperature.

### 3.1 Read Sensors

```rust
// src/application/tasks.rs — read_sensors()
async fn read_sensors(...) {
    tick_state.sensor_err = ServiceContainer::roaster_async_sensor_read().await.err();
    // Internally:
    // SensorController::read_sensors()
    //   → SensorConversionHub::sample()
    //       → Max31856::read_temperature_async() ×2 (parallel, 210 ms)
}
```

- **Fault debounce:** 5 consecutive ticks per channel (`SENSOR_FAULT_DEBOUNCE = 5`) before NaN + `fault_condition`.
- `last_temp_read` updates **only if at least one channel is clean** (prevents false PID stale‑hold).

### 3.2 Drain Commands

```rust
// src/application/tasks.rs — drain_commands()
async fn drain_commands(tick_state: &mut TickState) {
    let cmd_channel = ServiceContainer::get_artisan_channel();
    while let Ok(traced_command) = cmd_channel.try_receive() {
        let outcome = ServiceContainer::with_roaster_async(|roaster| {
            roaster.process_artisan_command(traced_command.command)
        }).await;
        // Emits STATUS/READ responses via output_channel
    }
}
```

### 3.3 Control Update

```rust
// src/application/tasks.rs — update_control_stage()
async fn update_control_stage(...) -> (Option<ControlUpdateSnapshot>, Option<SystemStatus>) {
    ServiceContainer::with_roaster_async(|roaster| roaster.update_control(Instant::now()))
}
```

→ Delegates to **`RoasterControl::update_control()`** (sync, see control logic below).

### 3.4 Telemetry Emit

```rust
// src/application/tasks.rs — emit_telemetry_stage()
async fn emit_telemetry_stage(...) {
    // Continuous # @ 1 Hz (DEFAULT_OUTPUT_INTERVAL_MS = 1000)
    // Epoch aligned to START (not to prior OT1/OT2)
    // MutableArtisanFormatter::format(&status) → output_channel

    // #DUMP ring‑buffer drain (outside 1 Hz gate)
    // Up to 4 rows/tick, re‑push to front if channel full (no loss)
    const MAX_DUMP_ROWS_PER_TICK: usize = 4;
}
```

---

## 4. Control Logic: `RoasterControl::update_control()`

`RoasterControl::update_control()` — **sync function** called from the control-update stage.

### 4.1 Safety Gates (evaluated in order; any triggers emergency)

```rust
// 1. Staleness guard
if last_temp_read > TEMP_VALIDITY_TIMEOUT_MS (1000 ms)
    → emergency_shutdown("Temperature sensor timeout")

// 2. SSR health check (mid‑roast)
actuator.periodic_health_check(current_time)

// 3. Comms idle
if (heater_energized || roast_active) &&
   now - last_command_received_at_ms > COMMS_IDLE_TIMEOUT_MS (15000)
    → emergency_shutdown("Comms idle timeout")

// 4. MAX_ROAST_TIME (three budgets)
//    START/PROFILE-anchored roast: 1800 s (MAX_ROAST_TIME_SECS)
//    PID;ON session before the charge: 3600 s (MAX_PID_UNCHARGED_SESSION_SECS)
//    Manual OT1 session without START: 5400 s (MAX_MANUAL_HEAT_SESSION_SECS)
//    Preheating EXCLUDED only while the firmware PID is the thing heating
if elapsed > limit_for(start)
    → emergency_shutdown("Maximum roast time exceeded")

// 5. Cooldown latch (STOP → fan 100% until BT < 60 °C; PID;OFF clears the emergency first)
if cooling_active && BT < COOLING_RELEASE_BEAN_TEMP_C (60.0) && BT finite > 0
    → cooling_active = false

// 6. Charge detection (bean drop)
//    BT history: 10 samples / 3 s (CHARGE_SAMPLE_TICK_DIV = 1)
//    Drop > CHARGE_DROP_THRESHOLD_C (6.0) → #CHARGE event

// 7. RoR Guards (TIERED)
//    HARD (> MAX_BT_RATE_OF_RISE_HARD = 1.0 °C/s): ROR_EXCEEDED_CONSECUTIVE_LIMIT = 3 ticks
//    SOFT (MAX_BT_RATE_OF_RISE = 0.75 .. 1.0 °C/s): ROR_SOFT_DEBOUNCE_LIMIT = 12 ticks (~3.7 s)
//    Armed only when the FIRMWARE PID is in control (artisan_control disarms) and
//    (Heating|Stable, or Idle with PID enabled and the heater energized)
//    BT‑only guard INDEPENDENT of PID channel (check_bt_rate vs check_rate_of_rise)

// 8. Probe stuck
//    PID mode: flat BT > PROBE_STUCK_TIMEOUT_SECS (120 s) → emergency
//    PID hot equilibrium at ≥ 50 % duty: warning 300 s / latch 600 s
//    Manual: warning at 120 s (ERR probe_stuck_warning), emergency at 300 s (PROBE_STUCK_MANUAL_LATCH_SECS)
```

### 4.2 Heater Output Selection

```rust
let desired_output = if safety.is_emergency_active() {
    0.0                                    // Emergency → heater OFF
} else if status.artisan_control {
    dispatch.artisan_manual_heater()       // Manual OT1/OT2 (if SSR Available)
} else if status.pid_enabled {
    update_pid_control(current_time)       // PID + profile following
} else {
    0.0
};
```

### 4.3 PID Control (`update_pid_control`)

`RoasterControl::update_pid_control()`

- **Throttle:** `pid_cycle_time_ms` (default 100 ms, configurable via `PID;CT`, clamped to `10..=60000` ms by the parser and again by the control handler)
- **RoR‑follow:** the follower's setpoint is stepped on every control tick; the temperature profile interpolation is suspended while RoR‑follow runs
- **Profile following:** interpolates `active_profile.target_at(elapsed_secs)`
- **Stale hold (in the output selector, before `update_pid_control` is called):** if sensor data > 500 ms old → hold last *applied* output (not PID intent)
- **Anti‑windup:** `PidFeedback { desired, applied, guard_busy }` → `dispatch.set_pid_feedback()`

### 4.4 SSR Write (Zero‑Cross Guarded)

```rust
// src/control/controllers/actuator.rs
actuator.apply_guarded_heater(desired, now, reject_on_busy, &mut status)
// - control_loop: reject_on_busy = false (never rejects, slew‑limits)
// - manual path: reject_on_busy = true (adopts setpoint for next window if busy)
```

### 4.5 Fan Selector (with Safety Interlock)

```rust
let fan_output = if safety.is_emergency_active() || cooling_active {
    100.0
} else if let (Some(profile), Some(start)) = (&fan_profile, profile_start_time) {
    profile.target_at(elapsed).unwrap_or(20.0)
} else {
    dispatch.artisan_manual_fan()
};

// HEATER↔FAN INTERLOCK: if heater > 0% and fan < 20% → force fan = 20%
if ssr_output > 0.0 && fan_output < FAN_MIN_SAFETY_PCT (20.0) {
    fan_output = FAN_MIN_SAFETY_PCT;
}
```

---

## 5. Event / Command Management

### 5.1 Input Path (Artisan → Firmware)

```
Artisan PC
    │ USB CDC / UART0 (GPIO20/21)
    ▼
uart_reader_task / usb_reader_task     [Event‑driven: RX interrupt]
    │ parse_line() → ArtisanCommand enum
    ▼
artisan_channel.try_send(TracedCommand)  [MPSC bounded cap=16]
    │
    ▼ control_loop_task → drain_commands()
ServiceContainer::with_roaster_async(|roaster| {
    roaster.process_artisan_command(cmd)
})
```

### 5.2 Command Dispatch (`process_artisan_command`)

`RoasterControl::process_artisan_command()` applies the safety-latch whitelist: monitoring,
handshake and stop commands are accepted while latched, with `PID;OFF` as the explicit recovery;
`START`, `PREHEAT`, `PID;ON` and every other re-energizing command are rejected with
`ERR fault_condition_active`. The authoritative command × latch matrix, the arming traps and the
error tokens are in [`PROTOCOL.md`](PROTOCOL.md) §11; `tests/latch_whitelist_matrix.rs` is the
executable spec behind it.

### 5.3 Internal Command Flow (`process_command`)

`RoasterControl::process_command()`

```rust
fn process_command(command: RoasterCommand, now: Instant) {
    if command == StopRoast {           // internal explicit recovery path
        stop_streaming();
        clear_emergency_explicit();     // Unlatch emergency, rearm SSR
        return;
    }

    // 1. Safety policy (emergency stop, overtemp, etc.)
    if safety.can_handle(command) {
        let outcome = safety.evaluate(command, &mut status);
        if outcome.emergency_active { apply_safety_outcome(); return Err }
        return Ok;
    }

    // 2. Manual policy (OT1/OT2, PID;OFF, etc.)
    if dispatch.can_handle_manual(command) {
        let outcome = dispatch.evaluate_manual_policy(command, &mut status);
        if outcome.success { apply_policy_outcome() } else { Err }
        return;
    }

    // 3. Dispatch (profile, streaming, config)
    match dispatch.process_command(command, now, &mut status) {
        CommandDispatchResult::StopStreaming → stop_streaming(),
        CommandDispatchResult::Handled(r) → r,
    }
}
```

Wire-level `PID;OFF` is handled before this internal path: `process_artisan_command` maps it to
`ArtisanCommand::Stop`, clears any active emergency latch, then calls `handle_stop()`. Because
`handle_stop()` runs `stop_streaming()`, the cooldown latch is re-armed after the emergency is
cleared. The internal `StopRoast` path has no production producer and exists only for explicit
recovery tests; it runs `stop_streaming()` and then `clear_emergency_explicit()`, which drops the
cooldown latch.

### 5.4 Output Path (Firmware → Artisan)

```
control_loop_task / command handlers
    │
    ▼ output_channel.try_send(formatted_string)  [MPSC bounded cap=16]
    │
    ▼ dual_output_task (Timer 5 ms, drains ≤4 msg/tick)
multiplexer.get_active_channel() → USB or UART
    │
    ▼ usb_cdc_write_bytes() / uart_write_bytes() + CRLF
    ▼
Artisan PC
```

### 5.5 Formatters

Wire formats are owned by [`PROTOCOL.md`](PROTOCOL.md); field semantics are owned by
[`INSTRUMENTATION.md`](INSTRUMENTATION.md). The implementation lives in
`src/output/artisan.rs` (`ArtisanFormatter`, `MutableArtisanFormatter`).

---

## 6. State Machine (RoasterState)

`src/config/constants.rs`

```
Idle ──PREHEAT──► Preheating ──START──► Heating ──converged (±2 °C)──► Stable
  ▲                    │                    │                    │
  │                    │                    ▼                    ▼
  │                    └───PID;OFF────────► Idle ◄──────────────┘ (hysteresis ±3 °C)
  │                         │
  └────EMERGENCY/FAULT──────► Error (latched)
                                │
                                ▼
                         PID;OFF → clear_emergency_explicit() → Idle
```

- **Emergency latch** (`safety.is_emergency_active()` + `status.fault_condition`): set by safety traps; cleared only by explicit operator recovery — `PID;OFF` (`ArtisanCommand::Stop`) or the internal `StopRoast` — both routing through `clear_emergency_explicit()`. `START`, `PREHEAT` and `PID;ON` never clear the latch.
- **Cooldown latch** (`cooling_active`): set by `stop_streaming()` (including a wire `STOP` or
  `PID;OFF`), cleared by BT < 60 °C (a real reading > 0), a new roast, a re-energizing
  `OT1>0`/`UP`, or the internal `StopRoast` recovery. A wire `PID;OFF` clears the emergency latch
  first but then runs `stop_streaming()`, so the fan stays at 100 % until BT falls below 60 °C.

---

## 7. Concurrency and Ownership

`RoasterControl` is held behind the `ServiceContainer` async mutex and accessed in short
`with_roaster_async(...)` closures. Reader tasks send into the bounded command channel; the control
loop drains it; output lines enter a bounded output channel consumed by the dual-output task. The
multiplexer uses a critical-section mutex because it is read from the output path. The ownership
diagram and channel capacities are in [`ARCHITECTURE.md`](ARCHITECTURE.md); the code map is in
[`FEATURE_MAP.md`](FEATURE_MAP.md).

## 8. Control-Loop Constants

| Constant | Value | Use |
|---|---|---|
| `CONTROL_LOOP_PERIOD_MS` | 100 | Nominal timer; real tick ≈310–330 ms |
| `MAX31856_CONVERSION_TIME_MS` | 210 | One-shot conversion wait |
| `TEMP_VALIDITY_TIMEOUT_MS` | 1000 | Staleness guard |
| `COMMS_IDLE_TIMEOUT_MS` | 15000 | Host-loss guard while heating |
| `MAX_ROAST_TIME_SECS` | 1800 | Roast budget anchored to START/PROFILE |
| `MAX_MANUAL_HEAT_SESSION_SECS` | 5400 | Manual `OT1` session cap |
| `MAX_PID_UNCHARGED_SESSION_SECS` | 3600 | `PID;ON` session before charge |
| `DEFAULT_OUTPUT_INTERVAL_MS` | 1000 | Continuous telemetry interval |
| `LOG_CAPACITY` | 256 | Roast ring-buffer samples |

Safety thresholds, rationale, and test evidence live in [`SAFETY_CASE.md`](SAFETY_CASE.md). Timing
constraints and the watchdog cadence live in [`ARCHITECTURE.md`](ARCHITECTURE.md).

## 9. Testing the Control Loop

Run the canonical host and feature-specific commands from [`DEVELOPMENT.md`](DEVELOPMENT.md). The
control-loop-specific coverage is:

- `control_loop_tick_simulated_sensors_full_pipeline` — full tick over simulated sensors.
- `tests/artisan_transcript_replay.rs` — wire-contract replay.
- `tests/full_roast_verification.rs` — deterministic roast and safety scenarios.
- `tests/core_golden.rs` — mode, recovery, and invariant trace.
- `tests/sensor_conversion.rs` with `regression` — numeric conversion math.

## 10. Related Documents

- [`ARCHITECTURE.md`](ARCHITECTURE.md) — system model, task graph, ownership, timing.
- [`CONTROL_CORE.md`](CONTROL_CORE.md) — normative mode, batch, and detector rules.
- [`SAFETY_CASE.md`](SAFETY_CASE.md) — hazards, guards, and automated evidence.
- [`PROTOCOL.md`](PROTOCOL.md) — command grammar and wire responses.
- [`INSTRUMENTATION.md`](INSTRUMENTATION.md) — STATUS fields and diagnostics.
- [`FEATURE_MAP.md`](FEATURE_MAP.md) — code locations and change recipes.
- [`DEVELOPMENT.md`](DEVELOPMENT.md) — build and test commands.

---

*Last updated: 2026-10-24.*
