# HIL tune log

Physical hardware-in-the-loop (HIL) calibration log for LibreRoaster.

This is a **template**: it starts empty and gains a row only when a calibration
session is actually run on real drum hardware. Do not copy simulated or
host-only values into it, and do not pre-fill the *Measured (HIL)* columns —
they are the record of what a real bench observed.

## Why this log exists

The host thermal plant (`ThermalPlantConfig::default()` in
`src/hardware/sensors/thermal_model.rs`) and several safety/guard constants are
**provisional**: they are tuned to pass host tests, not measured on a real
roaster. They must be recalibrated on real drum hardware before PID gains
derived from that plant are trusted for production. The normative reference is
[`HARDWARE.md`](HARDWARE.md) § *HIL calibration*; the on-device autotune
procedure is [`ARTISAN_ADVANCED.md`](ARTISAN_ADVANCED.md) § 4 (TUNE).

## Tunables pending HIL calibration

One row per parameter. Leave *Measured (HIL)* and *Decision* empty until a
session fills them. *Source* names the symbol rather than copying its value (this
index does not duplicate code — see [`README.md`](README.md) § Language and
Maintenance).

### Thermal plant — `ThermalPlantConfig::default()` (`thermal_model.rs`)

| Parameter | Source | Measured (HIL) | Decision |
|---|---|---|---|
| Drum time constant | `tau_drum_secs` | | |
| Bean coupling lag | `tau_bean_secs` | | |
| BT probe lag | `tau_bt_probe_secs` | | |
| ET probe lag | `tau_et_probe_secs` | | |
| Drum steady-state gain | `heater_gain_c_per_pct` | | |
| Fan cooling gain | `fan_gain_c_per_pct` | | |
| Moisture plateau start | `moisture_start_c` | | |
| Moisture plateau end | `moisture_end_c` | | |
| Moisture plateau factor | `moisture_factor` | | |
| First-crack exotherm start | `crack_start_c` | | |
| First-crack exotherm end | `crack_end_c` | | |
| First-crack boost | `crack_boost_c_per_s` | | |

### RoR guards — provisional pending HIL (`constants.rs`, `sensor.rs`)

| Parameter | Source | Measured (HIL) | Decision |
|---|---|---|---|
| Soft RoR threshold | `MAX_BT_RATE_OF_RISE` | | |
| Hard RoR threshold | `MAX_BT_RATE_OF_RISE_HARD` | | |
| Soft-band debounce limit | `ROR_SOFT_DEBOUNCE_LIMIT` | | |

### TUNE autotune procedure constants — `autotune.rs`

Listed for reference: these bound the on-device step test rather than the plant.
Confirm they still match the bench before trusting a `#TUNE` result.

| Role | Source |
|---|---|
| Baseline window | `TUNE_BASELINE_SECS` |
| Slope window | `TUNE_SLOPE_WINDOW_SECS` |
| Step-phase cap | `TUNE_STEP_MAX_SECS` |
| Dead-time rise | `TUNE_DEADTIME_RISE_C` |
| Base-duty window | `TUNE_MIN_BASE_DUTY` / `TUNE_MAX_BASE_DUTY` |
| Step window | `TUNE_MIN_STEP` / `TUNE_MAX_STEP` |
| Cold-probe floor | `TUNE_MIN_BT_C` |
| Overtemp abort margin | `TUNE_BT_ABORT_MARGIN_C` |
| Gain plausibility range | `TUNE_KP_MIN` / `TUNE_KP_MAX` |

## Calibration session log

One entry per physical session. Empty until the first bench run.

| Date | Board / firmware | Parameters touched | Result / decision | Notes |
|---|---|---|---|---|
| | | | | |

## TUNE autotune results (on-device)

Copy the `#TUNE kp=… ki=… kd=… k=… theta=… locked=…` line here after each
successful run — results are RAM-only (see [`ARTISAN_ADVANCED.md`](ARTISAN_ADVANCED.md) § 4).
Empty until the first run.

| Date | Board | Step | kp | ki | kd | k | theta | locked | Notes |
|---|---|---|---|---|---|---|---|---|---|
| | | | | | | | | | |

## Related documents

- [`HARDWARE.md`](HARDWARE.md) § *HIL calibration* — the normative requirement.
- [`ARTISAN_ADVANCED.md`](ARTISAN_ADVANCED.md) § 4 — the TUNE step-test procedure and pre-flight checklist.
- [`INSTRUMENTATION.md`](INSTRUMENTATION.md) — STATUS fields that carry the runtime diagnostics.