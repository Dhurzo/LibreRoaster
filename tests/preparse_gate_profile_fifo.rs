//! Regression test for the multiplexer's PRE-PARSE channel gate.
//!
//! Invariant under test: a PROFILE line arriving on an INACTIVE transport is
//! refused by `CommandMultiplexer::would_process_command` BEFORE the line is
//! parsed. The parser stages PROFILE/FANPROFILE/RORPROFILE payloads into
//! global FIFOs at PARSE time (`store_profile`), so refusing before parse is
//! exactly what keeps a dead channel's line from leaking an orphaned payload
//! into the FIFO — where a later session's `take_profile()` would silently
//! apply it to the wrong roast.
//!
//! This drives the real legacy transport entry points
//! (`uart::tasks::process_command_data` / `usb_cdc::tasks::process_usb_command_data`)
//! end-to-end and inspects the parser FIFO directly, so a refactor that moves
//! the gate AFTER `parse_artisan_command` (or drops it) fails here instead of
//! silently reintroducing the cross-channel profile leak.
//!
//! Kept as a single `#[test]` on purpose: the parser FIFO statics and the
//! `ServiceContainer` statics are process-global, so parallel tests in this
//! file could drain or activate each other's state.
//!
//! Run: cargo test --test preparse_gate_profile_fifo --features test \
//!      --target x86_64-unknown-linux-gnu

#![cfg(all(test, feature = "test", not(target_arch = "riscv32")))]
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

extern crate alloc;
extern crate std;

use std::boxed::Box;

use libreroaster::application::service_container::ServiceContainer;
use libreroaster::common::{StubFan, StubHeater};
use libreroaster::config::ArtisanCommand;
use libreroaster::control::RoasterControl;
use libreroaster::hardware::sensors::SensorConversionHub;
use libreroaster::hardware::uart::tasks::process_command_data;
use libreroaster::hardware::usb_cdc::tasks::process_usb_command_data;
use libreroaster::input::parser::{fan_profile_take, ror_profile_take, take_profile};
use libreroaster::input::ArtisanInput;

/// Build a `RoasterControl` with the supplied heater/fan (the test container
/// needs one registered, mirroring the interleaved-routing test setup).
fn make_control_with(
    heater: Box<dyn libreroaster::control::traits::Heater + Send>,
    fan: Box<dyn libreroaster::control::traits::Fan + Send>,
) -> RoasterControl {
    RoasterControl::new(heater, fan, SensorConversionHub::new()).expect("test control should build")
}

/// Drain every parser staging FIFO so the test starts from a known-empty state.
fn drain_profile_fifos() {
    while take_profile().is_some() {}
    while fan_profile_take().is_some() {}
    while ror_profile_take().is_some() {}
}

#[test]
fn inactive_channel_profile_is_refused_pre_parse_and_never_staged() {
    // ── Container + multiplexer setup (mirrors the interleaved-routing test) ──
    ServiceContainer::init_roaster(make_control_with(
        Box::new(StubHeater::new()),
        Box::new(StubFan::new()),
    ));
    ServiceContainer::init_artisan_input(ArtisanInput::new().expect("input should build"));
    // init_artisan_input does NOT register the multiplexer — without it the
    // routing gate is a no-op and every channel would be accepted.
    ServiceContainer::init_multiplexer();

    // Start from clean global state.
    drain_profile_fifos();
    let artisan_channel = ServiceContainer::get_artisan_channel();
    while artisan_channel.try_receive().is_ok() {}

    // USB claims the session with a plain (non-staged) command.
    process_usb_command_data(b"IO3 45\r");

    // ── The invariant: a PROFILE on the INACTIVE UART channel ──
    // The pre-parse gate (`would_process_command(Uart)`) refuses it because the
    // active channel is USB, so the line is never handed to the parser.
    process_command_data(b"PROFILE;0,180;120,200\r");

    // (1) No profile was staged. Had the gate run AFTER parsing, `store_profile`
    //     would have pushed this payload and a later session would consume it.
    assert!(
        take_profile().is_none(),
        "PROFILE on the inactive channel must be refused PRE-parse: the parser \
         stages payloads at parse time, so a refused line must leave the FIFO \
         empty (no orphaned profile for the next session)"
    );

    // (2) The refused line never reached the command queue either — only the
    //     session-activating IO3 command is queued.
    let mut queued = alloc::vec::Vec::new();
    while let Ok(traced) = artisan_channel.try_receive() {
        queued.push(traced.command);
    }
    assert_eq!(
        queued,
        alloc::vec![ArtisanCommand::SetFan(45)],
        "the inactive-channel PROFILE must not be enqueued"
    );

    // ── Positive control: the SAME line on the ACTIVE USB channel ──
    process_usb_command_data(b"PROFILE;0,180;120,200\r");

    // (3) It IS parsed and staged now (the gate accepts the active channel).
    let staged = take_profile().expect("PROFILE on the active channel must stage its payload");
    assert_eq!(
        staged.setpoints[0].temperature, 180.0,
        "the staged profile must be the one just sent"
    );

    // (4) And it reaches the command queue.
    let mut queued_after = alloc::vec::Vec::new();
    while let Ok(traced) = artisan_channel.try_receive() {
        queued_after.push(traced.command);
    }
    assert_eq!(
        queued_after,
        alloc::vec![ArtisanCommand::SetProfile],
        "the active-channel PROFILE must be enqueued"
    );
}
