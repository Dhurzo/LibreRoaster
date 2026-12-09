# LibreRoaster Protocol Reference

**Last updated:** 2026-12-09

This is the implementation-facing serial protocol reference for LibreRoaster. It describes what the
firmware accepts and emits, how the session behaves, and where compatibility with the official
Artisan application starts and stops.

STATUS field semantics and diagnostics live in [`INSTRUMENTATION.md`](INSTRUMENTATION.md). Artisan
device setup and connection workflows live in [`ARTISAN_CONNECTION.md`](ARTISAN_CONNECTION.md),
[`ARTISAN_MODES.md`](ARTISAN_MODES.md), and [`ARTISAN_ADVANCED.md`](ARTISAN_ADVANCED.md).

## 1. Transport model

LibreRoaster exposes the same protocol over two physical transports:

- **native USB CDC** on the ESP32-C3
- **UART0** at **115200 8N1**

The protocol is ASCII text. Commands are framed as lines. Responses are emitted as lines as well.

The codebase treats transport and protocol separately: transport readers own byte accumulation, the parser owns command decoding, and the formatter owns response shape.

## 2. Session model

The expected operator is the official Artisan application in Arduino/RPi-style serial mode.

In a normal session, Artisan:

1. opens the serial port,
2. optionally sends handshake commands,
3. polls `READ` repeatedly,
4. may request `STATUS` for deeper diagnostics,
5. sends actuation or PID/profile commands during the roast.

LibreRoaster does not require a complex session-establishment phase. It is intentionally permissive so a terminal, a script, or Artisan can all drive the device.

## 3. Handshake commands

The firmware accepts the standard startup-oriented commands Artisan commonly emits.

### `CHAN;<code>`

- Purpose: channel-map acknowledgement for Artisan startup
- Response: `#<code>`
- Semantics: the argument is **not** a plain polling rate. Its last two
  digits are the CH3/CH4 mask Artisan requests (`CHAN;xx34` enables both extra
  channels); the firmware records the raw code for observability but keeps
  its own telemetry cadence.

Example:

```text
CHAN;1200
#1200
```

### `UNITS;C` / `UNITS;F`

- Purpose: select display scale for temperature output
- Response: `#OK`

This updates the display conversion used by `READ`, `STATUS`, and temperature-bearing PID/setpoint output.

> The acknowledgement is `#`-prefixed (not `OK`) because Artisan's ArduinoTC4
> driver only accepts empty or `#`-prefixed lines during its initialisation
> handshake (`Arduino could not set temperature unit` otherwise, followed by
> an infinite re-init where `READ` never works). The reference TC4 firmware
> answers `# Changed units to C`/`# Changed units to F`.

### `FILT;<values>`

- Purpose: compatibility acknowledgement for Artisan startup configuration
- Response: `#OK`

Current behavior is intentionally shallow: the firmware acknowledges the command and stores only the first parsed value as protocol state. It does not implement the richer semantics that a desktop application might assume from the filter name.

> Same `#`-prefix handshake rationale as `UNITS` (`Arduino could not set
> filters` otherwise). The reference TC4 firmware stays silent here; `#OK`
> satisfies the same empty-or-`#` contract.

## 4. Polling responses

### `READ`

`READ` is the main temperature polling command. It is answered in the
drain phase of the same control tick — worst-case latency is one tick
(~310–330 ms: 100 ms timer + 210 ms MAX31856 conversion wait), inside
Artisan's ~0.5 s budget (0.1 s wait + 0.4 s timeout) with ~170 ms of
margin. A stretched tick (SPI fallback, LEDC-guard contention) can still
cost one `-1` sample; see `STATUS` latency fields for measurement.

#### PID disabled

Response shape:

```text
AMB,ET,BT,0.0,0.0
```

Field meaning:

1. ambient temperature (cold-junction mean of the healthy MAX31856 channels)
2. environment temperature
3. bean temperature
4. unused channel placeholder
5. unused channel placeholder

#### PID enabled

When PID is enabled, the formatter appends actuator and setpoint information:

```text
AMB,ET,BT,0.0,0.0,HEATER,FAN,SV
```

Additional fields:

6. heater output percentage
7. fan output percentage
8. active setpoint temperature

### Temperature-scale behavior

If `UNITS;F` is active, only temperature-bearing values are converted. Percent outputs remain percent outputs.

That is important for client code: heater and fan should never be interpreted as Fahrenheit-bearing fields.

## 5. Diagnostic telemetry

### `STATUS` / `STAT`

These commands return the deep telemetry line used for automation, debugging, and internal health monitoring.

Response shape:

```text
ET,BT,Heater,Fan,WatchdogOK,WatchdogFailures,LastWatchdogReason,LEDCGuardTimeouts,RegressionActive,PV,MV,IntegratorValue,DerivativeValue,SaturationFlag,IntegratorClampFlag,DerivativeAvailableFlag,CommandLatency,MaxCommandLatency,TempScale,FaultFlag
```

> The order above is normative; the formatter is `format_status_response()` in
> `src/output/artisan.rs`. Per-field types and semantics are owned by
> [`INSTRUMENTATION.md`](INSTRUMENTATION.md).

`STATUS` is the right interface for anything that needs runtime health, not just roast temperatures.

### Continuous telemetry (opt-in, `STREAM;ON`)

The spontaneous telemetry stream is OFF by default.
It is enabled only by an explicit `STREAM;ON` and disabled by `STREAM;OFF`
or any `STOP`/`OFF` (the stream state is session-scoped). `START`, `OT1`,
`OT2` and `PID;SV` do **not** enable it.

Rationale: the stream lines are spontaneous — they can occupy the response
slot of a `READ` on the shared wire (the ArduinoTC4 driver reads one line
per request). Artisan does not need the stream; it polls `READ`. Custom
clients that want live curves opt in explicitly.

When enabled, the control loop emits a telemetry line once per second
(`DEFAULT_OUTPUT_INTERVAL_MS`), not once per control tick (the real tick is
~310–330 ms). It is always prefixed with `#` so clients can distinguish it
from synchronous responses:

```text
#<time>,ET,BT,ROR,Gas
```

- `time`: elapsed seconds since `STREAM;ON` (the formatter resets at the stream-enable edge and again at the next roast start)
- `ET`, `BT`: environment and bean temperatures (display scale)
- `ROR`: rate of rise, in °C/min of the active display scale
- `Gas`: current heater output percentage

### `STREAM;ON` / `STREAM;OFF`

LibreRoaster extension (not part of the TC4 command set):

- `STREAM;ON` — enable the spontaneous `#` telemetry stream. Response: `#OK`.
- `STREAM;OFF` — disable it. Response: `#OK`.

Accepted while the safety latch is armed (zero actuator side effects, same
as `CHAN`/`UNITS`/`FILT`). The `#DUMP` ring-buffer feed is independent of
this flag: a roast always fills the recoverable log, whether or not the
stream is enabled.


Clients that only poll `READ` can ignore these lines; clients that stream
must treat any line beginning with `#` as asynchronous.

### `#CHARGE` event

When the firmware detects the bean-charge event (a BT drop of more than
`6.0 °C` within a ~3 s window), it emits a spontaneous event line:

```text
#CHARGE dt=NN.N
```

`dt` is the observed temperature drop. This is a one-shot event emitted at
charge detection time, not a periodic line. The wire copy is gated by the
streaming state (`STREAM;ON`, PID or manual control active) — detection
itself always runs and latches `charge_detected` in `STATUS`.

## 6. Manual actuator commands

### Delimiter forms

The TC4 serial spec (aArtisan "Serial Commands" note 2) allows the parameter
delimiter to be a comma, space, semicolon or equals sign for **every**
command. The firmware accepts **all four** for the manual actuator commands:

```text
OT1 75     OT1;75     OT1,75     OT1=75
IO3 50     IO3;50     IO3,50     IO3=50
```

Configurations documented for Artisan sliders/buttons classically use the
comma form (`OT1,{v}`, `IO3,{v}`); all are accepted.

### `OT1 <0-100>` / `OT1;<0-100>` / `OT1,<0-100>` / `OT1=<0-100>`

Sets heater power percentage. Accepts all four delimiter forms.

### `OT1,up` / `OT1,down`

TC4 step commands: move the heater duty by the internal step instead of
setting an absolute value. Maps to the same actuator path as `UP`/`DOWN`.

### `OT2 <0-100>` / `OT2;<0-100>` / `OT2,<0-100>` / `OT2=<0-100>`

Sets fan speed with decimal input support. Accepts all four delimiter forms.

Implementation behavior:

- parses as floating point,
- rounds to the nearest integer,
- clamps to the `0..100` range,
- marks whether clamping occurred.

If clamping occurs, the control layer emits an `ERR OT2_CLAMPED fan=<n> heater_unchanged`
notification so Artisan knows the value was sanitised. `OT2` is intentionally fan-only:
clamping the fan never changes the heater or PID state. This matches
`roaster_control/artisan_handlers.rs::handle_set_fan_speed`.

### `IO3 <0-100>` / `IO3;<0-100>` / `IO3,<0-100>` / `IO3=<0-100>`

Sets fan speed as an integer-oriented command path. Accepts all four delimiter forms.

### `DCFAN <0-100>` / `DCFAN,<0-100>`

TC4 fan command (added to the aArtisan spec 13-Apr-2014). Sets the fan duty
0-100 and maps to the same actuator path as `IO3`. No response is emitted.

> The reference TC4 firmware slews the duty at a maximum of 25 points/second
> to limit fan inrush on triac-driven roasters (Hottop). LibreRoaster drives
> the fan with a 25 kHz LEDC PWM (no triac inrush), so the duty is applied
> immediately and the slew is intentionally not implemented.

### `UP` / `DOWN`

Increment or decrement heater output in 5% steps.

### `STOP`

Emergency stop path. Heater is cut and fan is forced to 100%.

`STOP` arms the safety latch: while latched, only `READ`, `STATUS`, `STOP`,
`EmergencyStop`, `STREAM`, the handshake commands `CHAN`/`UNITS`/`FILT`, the
markers `CHARGE`/`DROP`, `TUNE;STATUS`, `RORPROFILE;OFF`, and the read-only `SIM;STATUS` are accepted (other commands return
`ERR handler_failed invalid_state:fault_condition_active`). `CHAN`/`UNITS`/`FILT` are
admitted deliberately: they have no actuator side effects, and rejecting
them would break Artisan reconnects (its ArduinoTC4 handshake fails on any
non-`#` line and re-initialises forever). The authoritative command × latch
matrix, with the arming traps and the full recovery sequence, is §11. Recovery:

`PID;OFF` — unconditional un-latch, returns to `Idle`; the cooldown latch still holds the fan
at 100 % until BT falls below 60 °C. `START` and `PREHEAT` are rejected while the latch is
armed: the operator must recover first, then start the next roast or preheat.

> Note: a bare `OFF` token is **not** parsed by the firmware (only the
> `PID;OFF` form is, in the PID subcommand parser). Earlier drafts of this
> document listed `OFF` as a recovery command; the parser rejects it with
> `ERR unknown_command`, so clients must send `PID;OFF`.

## 7. PID and roast-control commands

LibreRoaster accepts both Artisan-standard semicolon-delimited PID commands and a limited set of legacy comma variants.

### Supported forms

- `PID;ON` (enables the firmware PID; begins a roast when none is active, but NEVER clears a
  safety latch; recovery is `PID;OFF` only)
- `PID;OFF`
- `PID;SV;<temp>`
- `PID;T;<kp>;<ki>;<kd>`
- `PID;CHAN;<1-2>`
- `PID;CT;<ms>`
- `PID;LIMIT;<min>;<max>`
- `PID,ON`
- `PID,OFF`
- `PID,SV,<temp>`
- `PIDGAIN <kp> <ki> <kd>`
- `SETTARGET <temp>`
- `START`
- `PREHEAT <temp>`

Setpoints are accepted in the 50–300 °C range, but the firmware PID caps the target to 250 °C when regulating BT and to 290 °C when regulating ET (10 °C below each channel's over-temperature cutoff).

### `PREHEAT` and `START` state gating

`START` and `PREHEAT` are **ignored** (acknowledged with no state change, no
error) while a roast is actually active (`Heating`/`Stable`) — re-sending
either command mid-roast neither re-anchors the roast clock nor degrades the
state machine. Without this gate a mid-roast `PREHEAT` used to flip the state
to `Preheating`, silently disarming the rate-of-rise guard, the
maximum-roast-time budget and charge detection while the heater stayed
energized. A latched device is in `Error`: `START`/`PREHEAT` are rejected
there and the operator must recover with `PID;OFF` before preheating or
starting a new roast.

Relatedly, a **manual** heat session (`OT1`/`UP` takeover) that begins while
the state is `Preheating` is capped by `MAX_MANUAL_HEAT_SESSION_SECS`
(90 min) exactly like a manual session started from `Idle` — only a
firmware-PID preheat is exempt from the time budgets.

### Key validation rules

- target temperature values must parse as finite floats at the parser layer
  (NaN/Inf rejected); **there is no raw-numeric range check in the parser**.
  A parser-layer `50.0..=300.0` check would run on the raw display-unit value
  and reject legitimate °F setpoints such as `400` °F ≈ 204 °C. The
  `50–300 °C` range is enforced in the control layer **after** display-unit
  conversion to Celsius (`convert_from_display`), so `SETTARGET`, `PREHEAT`
  and `PROFILE` setpoints are validated in true °C.
- a `PROFILE` whose converted setpoint falls outside that range is rejected
  with `ERR handler_failed invalid_state:profile_temp_out_of_range`
- PID gains must parse as floats
- semicolon PID gains reject negative values
- PID cycle time accepts `10..=60000` ms (`PID;CT ≤ 60000`); values outside that range are rejected by the parser and clamped defensively in the control layer
- PID channel accepts `1..=2` (channel 1 = ET, channel 2 = BT; the
  firmware has exactly two thermocouple channels, so `3`/`4` are rejected
  with `ERR out_of_range`)

The firmware stores temperatures internally in Celsius and converts only on output.

## 8. Profile commands

### `PROFILE;t1,T1;t2,T2;...`

Loads a roast temperature profile into fixed-capacity profile storage.

### `FANPROFILE;t1,s1;t2,s2;...`

Loads a fan profile into fixed-capacity fan-profile storage.

### Profile-adjacent commands

| Command | Effect | Reply |
|---|---|---|
| `CHARGE` / `CHARGE;<g>` | Charge marker applied by the control tick; records batch weight. Kept through PREHEAT and for 5 s otherwise. | none |
| `DROP` | Drop marker; stops RoR-follow and re-arms charge detection. | none |
| `RORPROFILE;t,ror;...` | Load a RoR profile (≤16 points, 1–30 °C/min, increasing time). | `ERR handler_failed …:ror_profile_…` if invalid |
| `RORPROFILE;OFF` | Unload the RoR profile and stop RoR-follow; accepted while latched. | none |

`CHARGE;<g>` accepts decimals and rounds them. `READ` channels 3/4 carry the RoR target and
measured RoR only after `CHAN;xx34` (both trailing digits non-zero); with `CHAN;1200` they remain
`0.0,0.0`.

### Runtime behavior

The firmware interpolates linearly between setpoints and holds the final target after the last point.

This is a live-control feature, not a file-format import layer. LibreRoaster does not consume Artisan `.alog` profiles directly.

## 9. Diagnostic extensions

### `REG`

Triggers the over-temperature regression workflow. This is a firmware diagnostic feature, not a standard Artisan roasting feature.

Response:

- on builds with the `regression` feature, trigger accepted: `OK regression_started`
- on builds with the `regression` feature, a run is already pending
  (capacity-1 trigger still holds an unconsumed request): `ERR regression_busy`
- otherwise: `ERR regression_disabled`

### `TUNE`

`TUNE;<step>` starts a step-test autotune in manual mode on the BT channel only.
`TUNE;ABORT`, `TUNE;UNLOCK`, and `TUNE;STATUS` abort, accept host gains, or report the result;
`TUNE;STATUS` is also accepted while latched. A test emits `#TUNE …` on completion or
`ERR tune_<reason>` on failure. Any non-monitoring command during a test aborts it with
`ERR tune_aborted`. Workflow guidance is in [`ARTISAN_ADVANCED.md`](ARTISAN_ADVANCED.md).

### `SIM` (simulation builds only)

`SIM` drives the synthetic sensor source for automated tests. It is compiled
into builds with `simulated-sensors`; all other builds answer
`ERR sim_unavailable`. See [`SIMULATION.md`](SIMULATION.md) §3.4.2 for the
scenario workflow.

| Command | Ack / effect |
|---|---|
| `SIM;STATUS` | `#SIM;PLANT;bt=…;et=…;heater=…;fan=…;plant=…;frozen=…;bfault=0xNN;efault=0xNN` |
| `SIM;RESET` | `OK sim_reset`; only from `Idle` |
| `SIM;FAULT;<bt>;<et>` | `OK sim_fault`; MAX31856 fault-register masks (decimal or `0x` hex) |
| `SIM;CHARGE;<drop_c>` | `OK sim_charge`; plant-only cold-bean drop |
| `SIM;TEMP;<bt>;<et>` / `SIM;TEMP;OFF` | `OK sim_temp` / `OK sim_temp_cleared` |
| `SIM;FREEZE;ON` / `SIM;FREEZE;OFF` | `OK sim_frozen` / `OK sim_unfrozen` |

This is a test/debug surface, not a production roast control. It is not
whitelisted through a safety latch except for `SIM;STATUS`.

### `#DUMP`

Requests the roast ring-buffer dump.

This is also a LibreRoaster-specific extension and should be treated as a debugging/forensics surface rather than a guaranteed Artisan integration feature.

## 10. Error responses and acknowledgements

The formatter emits simple line-oriented acknowledgements and errors:

- `#<value>` for `CHAN` (e.g. `#1200`)
- `#OK` for `UNITS` and `FILT` — `#`-prefixed because Artisan's ArduinoTC4
  initialisation only accepts empty or `#`-prefixed handshake lines
- `OK regression_started` for `REG` (on builds with the `regression` feature)
- `ERR ...` for failures

Handler-level failures are emitted as `ERR handler_failed <token>:<source>`
(e.g. `ERR handler_failed invalid_state:profile_temp_out_of_range`, `ERR
handler_failed invalid_state:fault_condition_active`). Valid tokens:
`temperature_out_of_range`, `sensor_fault`, `invalid_state`, `pid_error`,
`hardware_error`, `emergency_shutdown`. The `:source` suffix is a
diagnostic discriminator, not a stable contract — client code should not
assume a rich structured error taxonomy.

The wire can also carry these transport/scheduling-level `ERR` lines:

- `ERR channel_full command_dropped` — the shared command channel was full; the command was dropped
- `ERR status_too_long` — a formatted response exceeded the output buffer
- `ERR command_ignored_inactive_channel` — command arrived on a channel the firmware is not currently serving
- `ERR buffer_overflow buffer_overflow` — the transport byte buffer overflowed (parse errors are `ERR <code> <message>`)
- `ERR regression_disabled` — `REG` sent on a build without the `regression` feature
- `ERR regression_busy` — `REG` sent while a previous request is still pending (regression builds only)
- `ERR OT2_CLAMPED fan=<n> heater_unchanged` — `OT2` value was clamped (see §6)
- `SAFETY WATCHDOG <reason>` — the software watchdog feed failed (emitted when the reason changes)
- `SAFETY LEDC-GUARD timeout` — an LEDC guard acquisition timed out (once per new timeout)
- `ERR safety_fault <reason>` — an internal trap (overtemperature, stale
  sensor, NaN reading, rate-of-rise, probe-stuck, comms-idle, max roast
  time, watchdog or actuator-write failure) armed the emergency latch. The
  `<reason>` text is a human-readable diagnostic (may contain spaces), not
  a stable contract. The line is emitted once per latch event; the STOP
  command path (operator-initiated) does not emit it.
- `ERR probe_stuck_warning` — BT has been flat (< 1 °C variation) with the heater on: after 120 s
  in manual/software-PID mode, after 300 s of a firmware-PID hot plateau (see below). Purely
  informational (a legitimately slow finish can hold BT flat at low duty);
  the latch lands at 300 s via `ERR safety_fault Probe stuck`. Emitted once
  per stuck episode. Firmware-PID mode latches directly at 120 s, except
  during a hot-equilibrium plateau (both probes flat, heater ≥ 50 %): there
  it emits this warning at 300 s and latches at 600 s.

> RoR-guard tiering: the `rate_of_rise_exceeded` trap
> is two-tier. Rates in the soft band (0.75–1.0 °C/s) latch only after ~3.7 s
> of sustained exceedance (12 consecutive control ticks); rates above
> 1.0 °C/s keep the fast 3-tick latch. A healthy light-roast turnaround
> spike (~3 s at 0.6 °C/s) therefore does not trip, while a genuine runaway
> still aborts within ~1 s. Both thresholds are provisional pending HIL
> calibration.

## 11. Safety latch state machine

While heating, the firmware continuously evaluates traps that require an
immediate stop of the roast. When a trap fires — or when the operator sends a
wire `STOP` — the firmware **arms the safety latch**: the heater is cut, the
fan is forced to 100 %, the state becomes `Error`, and every command that
could re-energize is rejected until the operator explicitly recovers with
`PID;OFF`.

This section is the single reference for the latch lifecycle. Per-command
rationale lives in the sections that own those commands (§5 `STREAM`, §6
`STOP`, §7 PID gating, §8–§9 diagnostic extensions); the hazard evidence is in
[`SAFETY_CASE.md`](SAFETY_CASE.md) (hazard 11) and the tick-level transitions
in [`CONTROL_LOOP.md`](CONTROL_LOOP.md) §6. The command × latch matrix below
is the executable spec behind `tests/latch_whitelist_matrix.rs`: that test
drives the real gate for every `ArtisanCommand` variant, and its
classification table is an exhaustive match — the compiler rejects the test
file when a new variant is added without a classification, so the whitelist
cannot grow silently.

### Arming the latch

Two producers, one latch:

| Producer | Wire signal | Behavior |
|---|---|---|
| Operator wire `STOP` | none | Emergency stop: arms the latch, cuts the heater (retried) and forces the fan to 100 %. Operator-initiated, so no `ERR safety_fault` line is emitted. Idempotent while already latched. |
| Internal traps | `ERR safety_fault <reason>` | Each trap routes through `emergency_shutdown()`: the line is emitted once per latch event, the latch arms, actuator outputs are zeroed, and RoR-follow stops. |

The internal traps, grouped (thresholds in `constants.rs`):

| Group | Trigger |
|---|---|
| Over-temperature | BT ≥ 260 °C (`OVERTEMP_THRESHOLD`) or ET ≥ 300 °C (`ET_OVERTEMP_THRESHOLD`) |
| Invalid temperature | a reading outside the finite sensor range |
| Stale / faulted sensor | no valid reading for 1 s (`TEMP_VALIDITY_TIMEOUT_MS`); NaN/Inf PV; consecutive sensor errors; comms-read error threshold |
| Comms idle | no command for 15 s while the heater is energized (`COMMS_IDLE_TIMEOUT_MS`) |
| Rate-of-rise | soft band 0.75–1.0 °C/s latches after 12 consecutive ticks (~3.7 s); hard band above 1.0 °C/s after 3 ticks (~1 s) — see §10 |
| Probe stuck | two-stage warn-then-latch (§10): manual/software-PID warns at 120 s, latches at 300 s; firmware-PID latches at 120 s except during a hot plateau (warn 300 s / latch 600 s) |
| Time budgets | 30-min roast (`MAX_ROAST_TIME_SECS`), 60-min uncharged `PID;ON` session (`MAX_PID_UNCHARGED_SESSION_SECS`), 90-min manual heat session (`MAX_MANUAL_HEAT_SESSION_SECS`) |
| Actuator write failure | heater or fan write fails mid-tick after the shared retry |
| Watchdog | the watchdog feed fails |

The `<reason>` text is a human-readable diagnostic, not a stable contract
(§10).

### While latched

- The state is `Error`, `fault_condition` is set, and STATUS field 20
  (`FaultFlag`) reports `1`.
- Heater output is zero and the fan is held at 100 %: the emergency fan
  stickiness is re-enforced on every control tick, so a failed fan write
  cannot silently drop the airflow over the hot bean mass.
- Every wire command is rejected except the whitelist below; the rejection is
  `ERR handler_failed invalid_state:fault_condition_active`.
- A rejected `PROFILE` / `FANPROFILE` / `RORPROFILE` also discards its own
  oldest staged payload: a refused command must not leave a staged setpoint
  behind for a later accept.

### Command × latch matrix

Accepted while latched (13):

| Wire command | Rationale |
|---|---|
| `READ` | monitoring — status snapshot |
| `STATUS` / `STAT` | monitoring — STATUS line (carries `FaultFlag=1`) |
| `TUNE;STATUS` | monitoring — report only; never starts a test |
| `SIM;STATUS` | monitoring — plant status (simulation builds) |
| `STOP` | safety — re-arms the latch (idempotent) |
| `PID;OFF` / `PID,OFF` | the only sanctioned recovery (below) |
| `CHAN;<code>` | handshake — records the code and acks; no actuator or latch side effect; rejecting it would break Artisan reconnects |
| `UNITS;C` / `UNITS;F` | handshake — display scale only |
| `FILT;<values>` | handshake — filter state only |
| `STREAM;ON` / `STREAM;OFF` | telemetry opt-in; no actuator effect |
| `CHARGE` / `CHARGE;<g>` | pure marker (DIFF E1) — never touches heater or fan |
| `DROP` | pure marker — stops RoR-follow; no actuator effect |
| `RORPROFILE;OFF` | unload only — no actuator effect |

Rejected while latched — everything else, grouped:

| Wire command | Class |
|---|---|
| `START`, `PREHEAT` | re-energizing; must never defeat a latched over-temp or stuck SSR (S2) |
| `PID;ON` | re-energizing; never clears the latch (H11) |
| `PID;SV`, `PID;T`, `PID;CHAN`, `PID;CT`, `PID;LIMIT`, `SETTARGET`, `PIDGAIN` | PID configuration |
| `PROFILE`, `FANPROFILE`, `RORPROFILE;<points>` | profile loading |
| `OT1`, `OT1,up`/`OT1,down`, `UP`, `DOWN`, `OT2`, `IO3`, `DCFAN` | manual actuator |
| `REG` | diagnostic trigger |
| `TUNE;<step>`, `TUNE;ABORT`, `TUNE;UNLOCK` | autotune control (only `TUNE;STATUS` is monitoring) |
| `SIM;<everything except STATUS>` | plant control (test/debug surface) |
| `#DUMP` | forensic dump — debugging surface, not monitoring |

### Recovery — `PID;OFF` is the only door back

`PID;OFF` (or `PID,OFF`; both parse to `ArtisanCommand::Stop`) is the
**only** sanctioned recovery, and it is unconditional:

1. Any active fault or emergency latch is cleared first — before the normal
   stop runs — so the host always has a reachable door back to `Idle`.
2. The roaster returns to `Idle`. The firmware PID loop is disarmed and
   re-armed from scratch by the next `START`/`PREHEAT`, so the first
   post-recovery tick cannot integrate error × latch-duration in a single
   step (H1).
3. The aborted roast's time anchors are dropped (N2) — the 30-minute budget
   cannot fire mid-preheat of the next, empty-drum session.
4. The normal stop then runs: heater cut, fan 100 %, and the **cooldown fan
   latch** is armed — the fan stays at 100 % until bean temperature drops
   below 60 °C (`COOLING_RELEASE_BEAN_TEMP_C`). A NaN or 0.0 °C reading never
   releases it: a faulted or unread probe must not silently cut the airflow.

Nothing else clears the latch:

- Wire `STOP` arms it (operator stop; idempotent while latched).
- `START`, `PREHEAT` and `PID;ON` are rejected while latched — a serial
  client cannot defeat the latch by sending `START` + `OT1` (S2, audit
  2026-10-16).
- The internal `StopRoast` command routes through the same
  `clear_emergency_explicit()` path, but it has no protocol producer.

Evidence: `tests/latch_whitelist_matrix.rs` (exhaustive matrix with
compiler-enforced classification), `tests/safety_repro_tests.rs` (S2), and the
H11 tests (`pid_on_rejected_while_latched_and_keeps_latch`,
`h11_pid_on_while_latched_is_rejected`).

## 12. Protocol edge cases that matter

### Display scale persistence

`UNITS` affects output formatting state, but that state is not persisted across power cycles. A reconnect without reboot may preserve the last scale until a new `UNITS` command is sent.

### `FILT` strictness

The parser rejects malformed `FILT` payloads: a non-numeric first token or a value above 100 yields `ERR invalid_value` ("reject, don't coerce"; see `parse_artisan_command()` in `src/input/parser.rs`). Only the first comma-separated token is used.

### `READ` vs `STATUS`

`READ` is for curve polling. `STATUS` is for operational introspection. Mixing those roles in an external client usually leads to confusion.

## 13. Compatibility boundary with the official Artisan app

LibreRoaster is compatible with Artisan where Artisan behaves like a serial controller speaking a TC4-flavored command set.

LibreRoaster is not intended to implement:

- Artisan’s `.alog` profile format,
- WebSocket device integration mode,
- Modbus integration mode,
- artisan.plus synchronization,
- vendor-specific device-driver behavior outside this serial surface.

That is why the protocol should be understood as **session compatibility**, not **ecosystem compatibility**.

## 14. Practical examples

### Basic startup sequence

```text
CHAN;1200
#1200
UNITS;C
#OK
FILT;70,70,70,70
#OK
READ
0.0,185.3,201.4,0.0,0.0
```

> The `#OK` acknowledgements for `UNITS`/`FILT` are required by Artisan's
> handshake: it raises `Arduino could not set temperature unit`/`... filters`
> on any non-`#` response and then re-initialises forever without ever
> polling `READ`.

### PID-driven session

Note that `PID;ON` and `PID;SV;...` are acknowledged **silently** — the
firmware does not emit an acknowledgement for them. The commands that do
produce acknowledgement lines are `CHAN` (`#<code>`), `UNITS`/`FILT`/`STREAM`
(`#OK`) and `REG` (`OK regression_started`). The wire transcript is:

```text
PID;ON
PID;SV;210
READ
25.0,185.3,201.4,0.0,0.0,75.0,45.0,210.0
```

### Deep diagnostics

```text
STATUS
120.3,150.5,75.0,50.0,1,0,none,0,0,150.5,88.5,37.1,-25.20,1,1,1,1250,5000,0,0
```

The STATUS line always carries **20 fields**; the final field is the
`FaultFlag` (`0` = normal, `1` = emergency fault active). Field 13
(`DerivativeValue`) is expressed in °C/min (or °F/min in Fahrenheit mode) —
the Artisan RoR convention — not °C/s.

## 15. Related documents

- [`ARCHITECTURE.md`](ARCHITECTURE.md) — task and ownership model behind the protocol.
- [`CONTROL_LOOP.md`](CONTROL_LOOP.md) — tick stages, command flow, and state transitions.
- [`INSTRUMENTATION.md`](INSTRUMENTATION.md) — STATUS fields, diagnostics, and TRACE.
- [`ARTISAN_CONNECTION.md`](ARTISAN_CONNECTION.md) — Artisan device setup and handshake.
- [`ARTISAN_MODES.md`](ARTISAN_MODES.md) — manual and profile roast workflows.
- [`ARTISAN_ADVANCED.md`](ARTISAN_ADVANCED.md) — CHARGE/DROP, RoR-follow, and TUNE workflows.
- `tests/artisan_transcript_replay.rs` — golden-transcript suite that pins the wire format.
- `tests/latch_whitelist_matrix.rs` — executable spec behind the §11 command × latch matrix.

---

*Last updated: 2026-12-09.*
