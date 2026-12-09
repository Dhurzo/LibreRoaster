//! ESP32-C3 driver for the MAX31856 thermocouple amplifier over shared SPI.
//!
//! Configures the device (Type-K, 50 Hz notch, one-shot conversion), reads the
//! 24-bit temperature register and fault status, and exposes a `Thermometer`
//! implementation. `boot_policy` decides whether a dead channel is tolerated.

use crate::control::traits::Thermometer;
use crate::control::RoasterError;
use crate::hardware::sensors::conversion::{convert_cj_temp, convert_raw_temp};
use embassy_time::{Duration, Instant, Timer};
use embedded_hal::spi::SpiDevice;

/// Type aliases for concrete SPI device types used in this application
/// These allow storing Max31856 with concrete types to enable async methods
#[allow(dead_code)]
#[cfg(target_arch = "riscv32")]
pub mod bt_spi {
    use crate::hardware::shared_spi::SpiDeviceWithCs;
    // Bean Temperature SPI type - using 'static for simplicity
    pub type BtSpi = SpiDeviceWithCs<
        'static,
        esp_hal::spi::master::Spi<'static, esp_hal::Blocking>,
        esp_hal::gpio::Output<'static>,
    >;
}

/// Concrete SPI device type alias for the **environment-temperature** MAX31856.
#[allow(dead_code)]
#[cfg(target_arch = "riscv32")]
pub mod et_spi {
    use crate::hardware::shared_spi::SpiDeviceWithCs;
    // Environment Temperature SPI type - using 'static for simplicity
    pub type EtSpi = SpiDeviceWithCs<
        'static,
        esp_hal::spi::master::Spi<'static, esp_hal::Blocking>,
        esp_hal::gpio::Output<'static>,
    >;
}

/// Errors surfaced by the MAX31856 driver and mapped into `RoasterError`.
#[derive(Debug, Clone, Copy)]
pub enum Max31856Error {
    /// SPI transaction to the device failed.
    CommunicationError { source: &'static str },
    /// Fault-status register reported a thermocouple fault.
    FaultDetected { source: &'static str },
    /// Decoded temperature fell outside the valid range.
    InvalidTemperature { source: &'static str },
}

/// Raw conversion payload returned by the MAX31856 driver.
pub struct Max31856Reading {
    /// 24-bit concatenated temperature register (LTCB0<<16 | LTCB1<<8 | LTCB2).
    pub raw_temp: u32,
    /// Fault-status register value read alongside the temperature.
    pub fault: u8,
    /// Cold-junction (board) temperature in °C, decoded from CJTH:CJTL in
    /// the same burst. Feeds the `AMB` field of the Artisan `READ` line.
    pub cj_temp_c: f32,
}

impl embedded_hal::spi::Error for Max31856Error {
    fn kind(&self) -> embedded_hal::spi::ErrorKind {
        match self {
            Max31856Error::CommunicationError { .. } => embedded_hal::spi::ErrorKind::Other,
            Max31856Error::FaultDetected { .. } => embedded_hal::spi::ErrorKind::Other,
            Max31856Error::InvalidTemperature { .. } => embedded_hal::spi::ErrorKind::Other,
        }
    }
}

impl From<Max31856Error> for RoasterError {
    fn from(e: Max31856Error) -> Self {
        match e {
            Max31856Error::CommunicationError { source } => RoasterError::SensorFault {
                source: Some(source),
            },
            Max31856Error::FaultDetected { source } => RoasterError::SensorFault {
                source: Some(source),
            },
            Max31856Error::InvalidTemperature { source } => RoasterError::TemperatureOutOfRange {
                source: Some(source),
            },
        }
    }
}

/// MAX31856 thermocouple amplifier driver parameterised over its SPI device.
pub struct Max31856<SPI> {
    spi: SPI,
}

impl<SPI> Max31856<SPI>
where
    SPI: SpiDevice,
{
    pub fn new(spi: SPI) -> Result<Self, Max31856Error> {
        let (dev, verified) = Self::new_tolerant(spi);
        if verified {
            Ok(dev)
        } else {
            Err(Max31856Error::CommunicationError {
                source: "channel_unverified_at_boot",
            })
        }
    }

    /// Configure the device without conditioning boot on the CR1 read-back.
    ///
    /// Returns `(device, verified)`. A device with `verified == false` is
    /// still usable: every read passes through the fault register and the
    /// `SENSOR_FAULT_DEBOUNCE` → NaN → hold path already degrades a dead
    /// channel safely at runtime.
    pub fn new_tolerant(spi: SPI) -> (Self, bool) {
        let mut max31856 = Max31856 { spi };

        // CR0 (0x80): CMODE=0 (normally off), 1SHOT=0, OCFAULT=01
        // (open-circuit detection on bits 5:4 per datasheet table for
        // register 00h/80h), FILT50=1 (50 Hz notch filter, bit 0).
        // Bit layout: 0b0001_0001 = 0x11. The 50 Hz filter is selected by
        // CR0 bit 0 (not CR1 bit 3); conversion time maxes at 185 ms (datasheet).
        let mut ok = max31856.write_register(0x80, 0x11).is_ok();
        // CR1 (0x81): AVGSEL=1 sample, TC TYPE = Type K (0011). Bits 3:0 = 0011.
        // The 50/60 Hz filter is NOT a CR1 field (it lives in CR0 bit 0).
        ok &= max31856.write_register(0x81, 0x03).is_ok();
        // Fault Mask (0x82): all faults enabled (0 = fault pin active on any fault)
        ok &= max31856.write_register(0x82, 0x00).is_ok();

        // H-1 (audit 2026-10-09): 0x03 is also CR1's power-on default, so the
        // read-back below cannot tell whether writes reach the chip. After a
        // warm MCU reset a chip with a dead MOSI line still holds its last
        // configuration and conversion and would pass. Prove the write path
        // with a non-default value first (AVGSEL = 2 samples, Type K = 0x13),
        // then restore 0x03.
        ok &= max31856.write_register(0x81, 0x13).is_ok();
        let probe = max31856.read_register(0x01).unwrap_or(0xFF);
        if probe != 0x13 {
            log::error!(
                "MAX31856: CR1 write probe read back 0x{:02X} != 0x13 — writes do not reach the chip (check MOSI)",
                probe
            );
            ok = false;
        }
        ok &= max31856.write_register(0x81, 0x03).is_ok();
        // Verify config register was written by reading it back
        let cr1 = max31856.read_register(0x01).unwrap_or(0xFF);
        log::info!("MAX31856 init: wrote CR1=0x03, read back CR1=0x{:02X}", cr1);
        if cr1 != 0x03 {
            log::error!(
                "MAX31856: CR1 read-back 0x{:02X} != 0x03 — channel NOT responding \
                 (check CS wiring, solder joints, 3V3 and MISO)",
                cr1
            );
            ok = false;
        }

        // Perform boot self-test (informational on failure).
        if ok {
            if let Err(e) = max31856.self_test() {
                log::warn!(
                    "MAX31856: boot self-test failed ({:?}) — channel degraded",
                    e
                );
                ok = false;
            }
        }

        (max31856, ok)
    }

    /// Perform boot self-test to verify MAX31856 initialization and basic functionality
    pub fn self_test(&mut self) -> Result<(), Max31856Error> {
        log::info!("MAX31856: Starting boot self-test");

        // 1. Verify CR0 register (CMODE=0, FILT50=1). Must match the value
        //    written in `new()` (0x11 = bit 4 + bit 0, see init comment).
        let cr0 = self.read_register(0x00).unwrap_or(0xFF);
        log::info!("MAX31856 self-test: CR0=0x{:02X} (expected 0x11)", cr0);
        if cr0 != 0x11 {
            log::warn!(
                "MAX31856 self-test: CR0 mismatch (expected 0x11, got 0x{:02X})",
                cr0
            );
        }

        // 2. Verify MASK register (all faults enabled = 0x00)
        let mask = self.read_register(0x02).unwrap_or(0xFF);
        log::info!("MAX31856 self-test: MASK=0x{:02X} (expected 0x00)", mask);
        if mask != 0x00 {
            log::warn!(
                "MAX31856 self-test: MASK mismatch (expected 0x00, got 0x{:02X})",
                mask
            );
        }

        // 3. Check fault register for open circuit (informational only).
        // Per the MAX31856 datasheet, Open Circuit is bit 0 (value 0x01).
        let fault = self.read_register(0x0F).unwrap_or(0xFF);
        if fault & 0x01 != 0 {
            log::warn!(
                "MAX31856 self-test: Open circuit detected (fault=0x{:02X})",
                fault
            );
        } else {
            log::info!(
                "MAX31856 self-test: No open circuit fault (fault=0x{:02X})",
                fault
            );
        }

        // 4. Perform one-shot conversion and verify temperature
        self.trigger_conversion()?;
        log::info!(
            "MAX31856 self-test: Conversion triggered, waiting {}ms (50Hz conversion time + OCFAULT budget)...",
            crate::config::constants::MAX31856_CONVERSION_TIME_MS
        );

        // Use `Instant::elapsed()` wall-clock wait for the conversion budget.
        // 50 Hz conversion time is ~185 ms per datasheet, plus ~10 ms for
        // the open-circuit detection step (OCFAULT=01, configured at init).
        // Use the project-wide `MAX31856_CONVERSION_TIME_MS` budget so all
        // sensor reads agree.
        let start = Instant::now();
        while start.elapsed()
            < Duration::from_millis(crate::config::constants::MAX31856_CONVERSION_TIME_MS)
        {
            // spin_loop hint yields to the scheduler on a pre-emptive RTOS
            core::hint::spin_loop();
        }

        let reading = self.read_conversion_result()?;
        let temperature = convert_raw_temp(reading.raw_temp);

        log::info!(
            "MAX31856 self-test: Temperature reading = {:.1}°C (raw={:#010x}, fault=0x{:02X})",
            temperature,
            reading.raw_temp,
            reading.fault
        );

        // 5. Verify temperature is within reasonable ambient range (-50°C to 100°C)
        if !(-50.0..=100.0).contains(&temperature) {
            log::warn!(
                "MAX31856 self-test: Temperature out of expected range: {:.1}°C",
                temperature
            );
        } else {
            log::info!("MAX31856 self-test: Temperature within expected range");
        }

        log::info!("MAX31856: Boot self-test completed");
        Ok(())
    }

    /// Program the device for Type-K thermocouples (CR1 = 0x03).
    pub fn configure_type_k(&mut self) -> Result<(), Max31856Error> {
        // Type K (TC TYPE = 0011). The 50 Hz filter lives in CR0 bit 0, not in CR1.
        self.write_register(0x81, 0x03)?;
        Ok(())
    }

    fn read_conversion_block(&mut self) -> Result<Max31856Reading, Max31856Error> {
        // Read all 6 bytes (0x0A-0x0F) in a single SPI burst: CJTH, CJTL,
        // LTCB0-2, fault. One burst guarantees every byte comes from the
        // same conversion update (datasheet requirement for both the CJ
        // pair and the LTC triplet).
        let mut rx_buffer = [0u8; 6];
        let mut operations = [
            embedded_hal::spi::Operation::Write(&[0x0A & 0x7F]), // Address with read bit (A7=0)
            embedded_hal::spi::Operation::Read(&mut rx_buffer),  // Read 6 bytes continuously
        ];

        match self.spi.transaction(&mut operations) {
            Ok(_) => (),
            Err(_) => {
                return Err(Max31856Error::CommunicationError {
                    source: "spi_read_conversion_block_failed",
                })
            }
        }

        // H13: a bus with MISO stuck LOW returns 0x00 in every byte — a
        // 0.0 °C temperature with a clean fault register, i.e. a VALID
        // reading that would drive the heater blind. An all-zero frame is
        // not a reading.
        if rx_buffer == [0u8; 6] {
            return Err(Max31856Error::CommunicationError {
                source: "all_zero_frame",
            });
        }

        let cj_temp_c = convert_cj_temp(rx_buffer[0], rx_buffer[1]);
        let raw_temp =
            ((rx_buffer[2] as u32) << 16) | ((rx_buffer[3] as u32) << 8) | (rx_buffer[4] as u32);
        let fault = rx_buffer[5];

        // High-frequency read path (~6/s): keep at `debug!` level so routine
        // reads do not flood the UART/USB channel carrying the Artisan protocol.
        log::debug!(
            "MAX31856 raw: cj=[0x{:02X},0x{:02X}] temp_reg=[0x{:02X},0x{:02X},0x{:02X}] fault=0x{:02X} raw_temp={:#010x}",
            rx_buffer[0],
            rx_buffer[1],
            rx_buffer[2],
            rx_buffer[3],
            rx_buffer[4],
            fault,
            raw_temp
        );

        Ok(Max31856Reading {
            raw_temp,
            fault,
            cj_temp_c,
        })
    }

    /// Synchronous temperature read with busy-wait delay.
    ///
    /// # Deprecation
    ///
    /// This method uses a blocking spin loop (`spin_loop()` × 1,600,000 iterations)
    /// instead of an async timer. Use `read_raw_temperature_async()` in all
    /// Embassy task contexts. This sync variant exists only for non-async test
    /// harnesses and initialization paths.
    #[deprecated = "Use read_raw_temperature_async() in async contexts"]
    pub fn read_raw_temperature(&mut self) -> Result<Max31856Reading, Max31856Error> {
        // One-shot value 0x51 (1SHOT | FILT50 | OCFAULT=01), same as the async path.
        self.write_register(0x80, 0x51)?;

        // Wait wall-clock conversion budget (`Instant::now` + spin until the
        // elapsed budget is exceeded). The async path uses
        // `Timer::after(...)`; this sync variant emulates it with the same
        // `embassy_time::Instant` already imported above.
        let start = Instant::now();
        while start.elapsed()
            < Duration::from_millis(crate::config::constants::MAX31856_CONVERSION_TIME_MS)
        {
            core::hint::spin_loop();
        }

        self.read_conversion_block()
    }

    /// Start a one-shot conversion (CR0 = 0x51: 1SHOT | FILT50 | OCFAULT).
    pub fn trigger_conversion(&mut self) -> Result<(), Max31856Error> {
        // CR0 with 1SHOT=1 (bit 6) triggers a single conversion in normally-off
        // mode. Preserve CMODE=0, OCFAULT settings from init, AND the 50 Hz
        // notch filter (bit 0 = FILT50). 0x51 = 0b0101_0001.
        self.write_register(0x80, 0x51)?;
        Ok(())
    }

    /// T5 (audit 2026-12-09): true once the one-shot conversion finished.
    /// The MAX31856 self-clears CR0.1SHOT (bit 6) when the conversion is done.
    pub fn conversion_done(&mut self) -> Result<bool, Max31856Error> {
        let cr0 = self.read_register(0x00)?;
        Ok(cr0 & 0x40 == 0)
    }

    /// Read the most recent conversion result (temperature + fault register).
    pub fn read_conversion_result(&mut self) -> Result<Max31856Reading, Max31856Error> {
        self.read_conversion_block()
    }

    pub async fn read_raw_temperature_async(&mut self) -> Result<Max31856Reading, Max31856Error> {
        // Trigger one-shot conversion in normally-off mode (CMODE=0, 1SHOT=1,
        // FILT50 preserved).
        self.write_register(0x80, 0x51)?;

        // 50 Hz conversion time is 185 ms max per datasheet; wait the full
        // `MAX31856_CONVERSION_TIME_MS` budget.
        Timer::after(Duration::from_millis(
            crate::config::constants::MAX31856_CONVERSION_TIME_MS,
        ))
        .await;

        self.read_conversion_block()
    }

    #[allow(deprecated)]
    pub fn read_temperature(&mut self) -> Result<f32, Max31856Error> {
        let reading = self.read_raw_temperature()?;
        // MAX31856 Fault Register (0x0F): Open(0x01), OVUV(0x02), TC Low(0x04),
        // TC High(0x08), CJ Low(0x10), CJ High(0x20), TC Range(0x40), CJ Range(0x80).
        // Any bit set is a fault.
        if reading.fault != 0 {
            return Err(Max31856Error::FaultDetected {
                source: "fault_bit_set",
            });
        }

        let temperature = convert_raw_temp(reading.raw_temp);

        if !(-200.0..=1350.0).contains(&temperature) {
            return Err(Max31856Error::InvalidTemperature {
                source: "value_out_of_range",
            });
        }

        Ok(temperature)
    }

    /// Async temperature read using embassy-time Timer instead of blocking spin loop.
    /// This prevents blocking the async executor during the 210 ms conversion delay.
    pub async fn read_temperature_async(&mut self) -> Result<f32, Max31856Error> {
        let reading = self.read_raw_temperature_async().await?;
        // MAX31856 Fault Register (0x0F): Open(0x01), OVUV(0x02), TC Low(0x04),
        // TC High(0x08), CJ Low(0x10), CJ High(0x20), TC Range(0x40), CJ Range(0x80).
        // Any bit set is a fault.
        if reading.fault != 0 {
            return Err(Max31856Error::FaultDetected {
                source: "fault_bit_set",
            });
        }

        let temperature = convert_raw_temp(reading.raw_temp);

        if !(-200.0..=1350.0).contains(&temperature) {
            return Err(Max31856Error::InvalidTemperature {
                source: "value_out_of_range",
            });
        }

        Ok(temperature)
    }

    /// Async temperature read with retry logic.
    /// Attempts up to max_retries + 1 times (so max_retries=2 means 3 total attempts).
    /// Waits fixed 10ms between retries using embassy-time Timer.
    ///
    /// Q6 (core audit 2026-10-09): each attempt costs a full ~210 ms
    /// conversion wait — do NOT call this in the control-loop tick (it blows
    /// the ~310 ms tick toward the 1000 ms software-watchdog trip). No
    /// in-loop callers today.
    pub async fn read_with_retry(&mut self, max_retries: u8) -> Result<f32, Max31856Error> {
        let mut last_error = Max31856Error::CommunicationError {
            source: "retry_limit_reached",
        };

        for attempt in 0..=max_retries {
            match self.read_temperature_async().await {
                Ok(temp) => return Ok(temp),
                Err(e) => {
                    last_error = e;
                    // Wait 10ms before retry (not on last attempt)
                    if attempt < max_retries {
                        Timer::after(Duration::from_millis(10)).await;
                    }
                }
            }
        }

        Err(last_error)
    }

    fn write_register(&mut self, address: u8, value: u8) -> Result<(), Max31856Error> {
        let mut operations = [embedded_hal::spi::Operation::Write(&[address, value])];

        match self.spi.transaction(&mut operations) {
            Ok(_) => Ok(()),
            Err(_) => Err(Max31856Error::CommunicationError {
                source: "spi_write_failed",
            }),
        }
    }

    fn read_register(&mut self, address: u8) -> Result<u8, Max31856Error> {
        // MAX31856 SPI: A7=0 for read, A7=1 for write.
        // Two separate phases: address then data.
        let mut rx_buffer = [0u8; 1];
        let mut operations = [
            embedded_hal::spi::Operation::Write(&[address & 0x7F]),
            embedded_hal::spi::Operation::Read(&mut rx_buffer),
        ];

        match self.spi.transaction(&mut operations) {
            Ok(_) => Ok(rx_buffer[0]),
            Err(_) => Err(Max31856Error::CommunicationError {
                source: "spi_read_failed",
            }),
        }
    }
}

/// Boot decision for the dual-channel thermocouple setup.
pub fn boot_policy(bt_ok: bool, et_ok: bool) -> Result<(), Max31856Error> {
    if bt_ok || et_ok {
        Ok(())
    } else {
        Err(Max31856Error::CommunicationError {
            source: "no_thermocouple_channel_responded",
        })
    }
}

impl<SPI> Thermometer for Max31856<SPI>
where
    SPI: SpiDevice + Send,
{
    fn read_temperature(&mut self) -> Result<f32, RoasterError> {
        Self::read_temperature(self).map_err(|e| e.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_spi_error_kind() {
        use embedded_hal::spi::Error as _;
        let err = Max31856Error::CommunicationError { source: "test" };
        assert!(matches!(err.kind(), embedded_hal::spi::ErrorKind::Other));
    }

    #[derive(Debug, Clone, Copy, PartialEq)]
    struct SpiFault;

    impl embedded_hal::spi::Error for SpiFault {
        fn kind(&self) -> embedded_hal::spi::ErrorKind {
            embedded_hal::spi::ErrorKind::Other
        }
    }

    /// Minimal scripted MAX31856: 16 register slots, optional fault injection.
    /// The driver only uses `transaction` with Write (A7=1 → register write)
    /// and Write(addr)+Read sequences.
    struct ScriptedSpi {
        registers: [u8; 16],
        /// Fail every transaction (dead chip / bad wiring).
        fail_all: bool,
        /// Succeed writes but fail reads (self-test conversion failure).
        fail_reads: bool,
        /// Writes do not stick (absent chip: no device to store them).
        no_store: bool,
    }

    impl ScriptedSpi {
        /// A healthy device: CR0=0x11, CR1=0x03, MASK=0x00, no faults, and a
        /// conversion block encoding 25.0 °C (25 × 128 = 3200 = 0x0C80).
        fn healthy() -> Self {
            let mut registers = [0u8; 16];
            registers[0x00] = 0x11;
            registers[0x01] = 0x03;
            registers[0x02] = 0x00;
            registers[0x0C] = 0x00;
            registers[0x0D] = 0x0C;
            registers[0x0E] = 0x80;
            registers[0x0F] = 0x00;
            Self {
                registers,
                fail_all: false,
                fail_reads: false,
                no_store: false,
            }
        }

        /// An absent chip: MISO floats, reads return 0xFF and writes vanish.
        fn absent() -> Self {
            Self {
                registers: [0xFF; 16],
                fail_all: false,
                fail_reads: false,
                no_store: true,
            }
        }
    }

    impl embedded_hal::spi::ErrorType for ScriptedSpi {
        type Error = SpiFault;
    }

    impl embedded_hal::spi::SpiDevice<u8> for ScriptedSpi {
        fn transaction(
            &mut self,
            operations: &mut [embedded_hal::spi::Operation<'_, u8>],
        ) -> Result<(), SpiFault> {
            if self.fail_all {
                return Err(SpiFault);
            }
            let mut pending_read_addr: Option<u8> = None;
            for op in operations.iter_mut() {
                match op {
                    embedded_hal::spi::Operation::Read(buf) => {
                        if self.fail_reads {
                            return Err(SpiFault);
                        }
                        let addr = pending_read_addr.unwrap_or(0) as usize;
                        for (i, byte) in buf.iter_mut().enumerate() {
                            *byte = self.registers[(addr + i) & 0x0F];
                        }
                        pending_read_addr = None;
                    }
                    embedded_hal::spi::Operation::Write(bytes) => {
                        if bytes.len() >= 2 && bytes[0] & 0x80 != 0 {
                            let reg = (bytes[0] & 0x7F) as usize;
                            if !self.no_store {
                                self.registers[reg & 0x0F] = bytes[1];
                            }
                        } else if !bytes.is_empty() {
                            pending_read_addr = Some(bytes[0] & 0x7F);
                        }
                    }
                    embedded_hal::spi::Operation::Transfer(read, write) => {
                        if self.fail_reads {
                            return Err(SpiFault);
                        }
                        let addr = pending_read_addr.unwrap_or(0) as usize;
                        for (i, byte) in read.iter_mut().enumerate() {
                            *byte = self.registers[(addr + i) & 0x0F];
                        }
                        let _ = write;
                        pending_read_addr = None;
                    }
                    embedded_hal::spi::Operation::TransferInPlace(buf) => {
                        if self.fail_reads {
                            return Err(SpiFault);
                        }
                        let _ = buf;
                    }
                    embedded_hal::spi::Operation::DelayNs(_) => {}
                }
            }
            Ok(())
        }
    }

    #[test]
    fn new_tolerant_verifies_healthy_chip() {
        let (dev, verified) = Max31856::new_tolerant(ScriptedSpi::healthy());
        assert!(verified, "healthy device must verify");
        // The device remains usable for register reads.
        assert_eq!(dev.spi.registers[0x01], 0x03);
    }

    #[test]
    fn new_tolerant_degrades_on_cr1_mismatch() {
        let (dev, verified) = Max31856::new_tolerant(ScriptedSpi::absent());
        assert!(!verified, "absent device must NOT verify");
        // Still usable: a subsequent register read returns the floating 0xFF
        // (the runtime fault path, not the boot path, decides what to do).
        assert_eq!(dev.spi.registers[0x01], 0xFF);
    }

    #[test]
    fn new_tolerant_degrades_when_writes_do_not_stick() {
        // H-1: warm reset with a dead MOSI line — the chip still holds a
        // healthy configuration and conversion, but no write lands.
        let mut spi = ScriptedSpi::healthy();
        spi.no_store = true;
        let (_dev, verified) = Max31856::new_tolerant(spi);
        assert!(!verified, "a chip that ignores writes must NOT verify");
    }

    #[test]
    fn new_tolerant_degrades_on_write_failure() {
        let mut spi = ScriptedSpi::healthy();
        spi.fail_all = true;
        let (_dev, verified) = Max31856::new_tolerant(spi);
        assert!(!verified, "write failure must degrade the channel");
    }

    #[test]
    fn new_tolerant_degrades_on_self_test_read_failure() {
        let mut spi = ScriptedSpi::healthy();
        spi.fail_reads = true;
        let (_dev, verified) = Max31856::new_tolerant(spi);
        assert!(!verified, "self-test read failure must degrade the channel");
    }

    #[test]
    fn new_keeps_hard_fail_contract() {
        let result = Max31856::new(ScriptedSpi::absent());
        assert!(matches!(
            result,
            Err(Max31856Error::CommunicationError {
                source: "channel_unverified_at_boot"
            })
        ));
    }

    #[test]
    fn new_accepts_healthy_chip() {
        let result = Max31856::new(ScriptedSpi::healthy());
        assert!(result.is_ok(), "healthy device must pass new()");
    }

    #[test]
    fn boot_policy_allows_single_channel() {
        assert!(boot_policy(true, false).is_ok());
        assert!(boot_policy(false, true).is_ok());
        assert!(boot_policy(true, true).is_ok());
    }

    #[test]
    fn boot_policy_rejects_no_channels() {
        assert!(matches!(
            boot_policy(false, false),
            Err(Max31856Error::CommunicationError {
                source: "no_thermocouple_channel_responded"
            })
        ));
    }

    #[test]
    fn conversion_block_rejects_all_zero_frame() {
        // H13: MISO stuck LOW returns 0x00 in every byte — a 0.0 °C
        // temperature with a clean fault register. An all-zero frame is
        // not a reading.
        let mut dev = Max31856 {
            spi: ScriptedSpi {
                registers: [0u8; 16],
                fail_all: false,
                fail_reads: false,
                no_store: false,
            },
        };
        assert!(matches!(
            dev.read_conversion_block(),
            Err(Max31856Error::CommunicationError {
                source: "all_zero_frame"
            })
        ));
    }

    #[test]
    fn conversion_block_decodes_cj_and_temp() {
        // CJTH:CJTL = 0x19:0x00 → 25.0 °C (14-bit code 1600 × 0.015625);
        // LTC bytes come from the healthy fixture, fault must stay clean.
        let mut spi = ScriptedSpi::healthy();
        spi.registers[0x0A] = 0x19;
        spi.registers[0x0B] = 0x00;
        let mut dev = Max31856 { spi };
        let reading = dev
            .read_conversion_block()
            .expect("healthy burst must decode");
        assert!((reading.cj_temp_c - 25.0).abs() < 0.001);
        assert_eq!(reading.fault, 0x00);
    }
}
