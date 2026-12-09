//! T9 (audit 2026-12): UART legacy overflow-then-clean-command in the same
//! read chunk — the legacy byte path must behave like the generic transport
//! and like the fixed USB path (fd2ae1e).
//!
//! BUG-2c-1 (audit 2026-10-16) fixed the generic transport
//! (`transport_tasks::process_event_queue`): after emitting `ERR
//! buffer_overflow` it keeps draining, so a complete clean command queued in
//! the same read chunk behind the overflow terminator executes in that drain
//! turn instead of being parked until the next byte arrives. P1-5 (fd2ae1e)
//! extended the same discipline to the legacy USB CDC byte path.
//!
//! The legacy UART byte path (`uart::tasks::process_command_data`) kept the
//! identical return-on-overflow shape the USB fix removed: on a line longer
//! than the 256-byte assembly buffer it emitted `ERR command_too_long` and
//! RETURNED, dropping the rest of the chunk — including a clean command that
//! had already arrived. fd2ae1e's own commit note flagged this twin as the
//! follow-up; this test pins it at the UART seam (mirror of
//! `tests/usb_overflow_drain.rs`):
//!
//! 1. a line longer than the 256-byte line buffer, followed by a complete
//!    valid command (`READ\r\n`) in the SAME chunk, surfaces `ERR
//!    buffer_overflow` — the same token the generic transport emits for an
//!    over-long line (PROTOCOL.md §10) — and the clean command executes in the
//!    same drain turn;
//! 2. the line-assembly state machine ends clean: a subsequent command in a
//!    later chunk works normally.
//!
//! Kept as a single `#[test]` on purpose: the `ServiceContainer` statics are
//! process-global, so parallel tests in this file could drain or activate each
//! other's channels.
//!
//! Run: cargo test --test uart_overflow_drain --features test \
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
use libreroaster::input::ArtisanInput;

#[test]
fn uart_overflow_then_clean_command_in_same_chunk_executes() {
    // ── Container + multiplexer setup (mirrors usb_overflow_drain) ──
    ServiceContainer::init_roaster(
        RoasterControl::new(
            Box::new(StubHeater::new()),
            Box::new(StubFan::new()),
            SensorConversionHub::new(),
        )
        .expect("test control should build"),
    );
    ServiceContainer::init_artisan_input(ArtisanInput::new().expect("input should build"));
    ServiceContainer::init_multiplexer();

    let artisan_channel = ServiceContainer::get_artisan_channel();
    let output_channel = ServiceContainer::get_output_channel();
    while artisan_channel.try_receive().is_ok() {}
    while output_channel.try_receive().is_ok() {}

    // Activate the UART session with a plain command so the overflow ERR routes
    // to the output channel and the clean command is accepted.
    process_command_data(b"READ\r");
    while artisan_channel.try_receive().is_ok() {}
    while output_channel.try_receive().is_ok() {}

    // ONE chunk: a line longer than the 256-byte line buffer, its CRLF
    // terminator, then a complete clean command — exactly the byte burst a
    // reader can legally deliver from a single `read_bytes` sequence.
    let mut chunk = alloc::vec![b'X'; 300];
    chunk.push(b'\r');
    chunk.push(b'\n');
    chunk.extend_from_slice(b"READ\r\n");
    process_command_data(&chunk);

    // (1) The overflow surfaces as `ERR buffer_overflow` — the token the
    //     generic transport emits for an over-long line (PROTOCOL.md §10).
    let mut lines = alloc::vec::Vec::new();
    while let Ok(line) = output_channel.try_receive() {
        lines.push(line.as_str().to_string());
    }
    assert!(
        lines.iter().any(|l| l.starts_with("ERR buffer_overflow")),
        "the over-long line must surface as ERR buffer_overflow, got {:?}",
        lines
    );
    assert!(
        !lines.iter().any(|l| l.starts_with("ERR command_too_long")),
        "the legacy path must not emit a transport-specific token the generic \
         transport never emits, got {:?}",
        lines
    );
    assert!(
        !lines.iter().any(|l| l.contains("empty_command")),
        "the CRLF pair after the overflow must not emit a spurious \
         empty_command (the generic transport emits exactly one ERR), got {:?}",
        lines
    );

    // (2) ...AND the clean command queued behind it in the same chunk executed
    //     in this same drain turn (not parked until the next byte).
    let mut cmds = alloc::vec::Vec::new();
    while let Ok(traced) = artisan_channel.try_receive() {
        cmds.push(traced.command);
    }
    assert_eq!(
        cmds,
        alloc::vec![ArtisanCommand::ReadStatus],
        "the post-overflow clean command from the same chunk must execute"
    );

    // (3) The line-assembly state machine ends clean: a subsequent command in
    //     a later chunk works normally.
    process_command_data(b"IO3 45\r");
    let mut cmds_after = alloc::vec::Vec::new();
    while let Ok(traced) = artisan_channel.try_receive() {
        cmds_after.push(traced.command);
    }
    assert_eq!(
        cmds_after,
        alloc::vec![ArtisanCommand::SetFan(45)],
        "the line-assembly state machine must end clean after an overflow"
    );
}
