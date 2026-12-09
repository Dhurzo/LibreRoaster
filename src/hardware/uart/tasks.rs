//! UART reader task and legacy command-processing helpers.
//!
//! Implements the `RxSource` trait for UART, defines the static transport
//! config/state, and exposes the thin `uart_reader_task` wrapper plus the
//! multiplexer-aware response/stream senders and the legacy direct-processing
//! path used by tests.

use crate::application::queue_metrics::record_queue_depth;
use crate::application::service_container::ServiceContainer;
use crate::hardware::transport_tasks::{
    run_reader_task, RxSource, TransportConfig, TransportRxState,
};
use crate::input::multiplexer::CommChannel;
use crate::input::parser::ParseError;
use crate::logging::traceability::{trace_command_enqueue, TracedCommand, TRACE_EVENT_MAX_LEN};
use heapless::{String, Vec};
use log::debug;

use super::driver;

/// UART-specific RxSource implementation.
pub struct UartRx;

impl RxSource for UartRx {
    type Error = crate::hardware::uart::driver::UartError;

    async fn read_bytes(buffer: &mut [u8]) -> Result<usize, Self::Error> {
        driver::uart_read_bytes(buffer).await
    }
}

// Output goes through `dual_output_task` via the shared output channel;
// the embedded driver `uart_write_bytes` is still re-exported in case a
// future transport wants it directly.

/// UART transport configuration.
static UART_CONFIG: TransportConfig = TransportConfig {
    name: "UART",
    channel: CommChannel::Uart,
    reader_start_delay_ms: 10,
    writer_start_delay_ms: 20,
    reader_poll_interval_ms: 10,
};

/// UART transport receive state (static allocation).
static UART_STATE: TransportRxState = TransportRxState::new();

/// UART reader task - thin wrapper around generic implementation.
#[cfg_attr(target_arch = "riscv32", embassy_executor::task)]
pub async fn uart_reader_task() {
    run_reader_task(UartRx, &UART_STATE, &UART_CONFIG).await;
}

/// Send a response via UART (multiplexer-aware).
pub async fn send_response(response: &str) -> Result<(), crate::input::InputError> {
    let output_channel = ServiceContainer::get_output_channel();
    let line = String::<TRACE_EVENT_MAX_LEN>::try_from(response)
        .map_err(|_| crate::input::InputError::BufferFull)?;
    crate::hardware::error_counters::try_send_output(output_channel, line);
    Ok(())
}

/// Send streaming data via UART (multiplexer-aware).
pub async fn send_stream(data: &str) -> Result<(), crate::input::InputError> {
    let output_channel = ServiceContainer::get_output_channel();
    let line = String::<TRACE_EVENT_MAX_LEN>::try_from(data)
        .map_err(|_| crate::input::InputError::BufferFull)?;
    crate::hardware::error_counters::try_send_output(output_channel, line);
    Ok(())
}

/// Process command data directly (legacy compatibility, mainly for tests).
///
/// Processes each complete line in `data` in order; a trailing unterminated
/// fragment is dropped (matching the event-queue path's behaviour), and a
/// bare terminator still surfaces as an `EmptyCommand` parse error exactly
/// once per empty line.
///
/// BUG-2c-1 discipline (audit 2026-10-16, extended to the legacy USB path by
/// P1-5/fd2ae1e): a line longer than the 256-byte assembly buffer is an
/// overflow. The corrupted line is surfaced as `ERR buffer_overflow` — the
/// same token the generic transport emits for an over-long line
/// (`push_to_event_queue` + `process_event_queue`, PROTOCOL.md §10) — and the
/// drain CONTINUES: the rest of the chunk is consumed until the corrupted
/// line's terminator, then normal line assembly resumes. A complete clean
/// command queued behind the overflow in the same chunk therefore executes in
/// this same turn instead of being parked (the old `return` dropped the whole
/// rest of the chunk). Mirrors `usb_cdc::tasks::process_usb_command_data`.
pub fn process_command_data(data: &[u8]) {
    // For test compatibility, we process directly without the event queue
    const COMMAND_BUFFER_SIZE: usize = 256;
    let mut command = Vec::<u8, COMMAND_BUFFER_SIZE>::new();
    let mut processed_any = false;
    // While true, bytes are consumed WITHOUT assembly until the corrupted
    // line's terminator arrives (mirrors `EventQueueOverflow::discarding` in
    // the generic transport), so the bytes after an overflow are not
    // mis-assembled into the next command.
    let mut discarding = false;

    for &byte in data {
        if discarding {
            if byte == 0x0D || byte == 0x0A {
                discarding = false;
                // The corrupted line's terminator closes its overflow event.
                // Mark a line as seen so the trailing LF of a CRLF pair does
                // not emit a second (spurious) EmptyCommand — the generic
                // transport emits exactly one ERR per overflow.
                processed_any = true;
            }
            continue;
        }

        if byte == 0x0D || byte == 0x0A {
            // A line is due when it holds bytes, or when this is the very
            // first terminator of the buffer (bare `\r` = empty command).
            // A terminator right after a completed line (the `\n` of a
            // CRLF pair) must NOT emit a second EmptyCommand error.
            if !command.is_empty() || !processed_any {
                handle_command_data_internal(&command);
                processed_any = true;
                command.clear();
            }
            continue;
        }

        if command.push(byte).is_err() {
            // Line-buffer overflow: surface it like the generic transport and
            // keep draining the chunk (do NOT return — a clean command behind
            // the overflow must still execute this turn).
            send_parse_error_internal(ParseError::BufferOverflow);
            command.clear();
            discarding = true;
        }
    }
}

/// Internal command handler for legacy/compatibility path.
fn handle_command_data_internal(data: &[u8]) {
    // Skip parsing — and with it the parser-side PROFILE/FANPROFILE FIFO side
    // effects — for lines the multiplexer gate would refuse (inactive
    // transport). Mirrors the pre-parse gate in
    // `transport_tasks::process_event_queue`; `would_process_command` is a
    // pure predicate that never activates the channel.
    let accepted = critical_section::with(|cs| {
        let multiplexer = ServiceContainer::get_multiplexer();
        let guard = multiplexer.borrow(cs).borrow();
        guard
            .as_ref()
            .is_none_or(|mux| mux.would_process_command(CommChannel::Uart))
    });
    if !accepted {
        return;
    }

    let parse_result = if data.is_empty() {
        Err(ParseError::EmptyCommand)
    } else {
        core::str::from_utf8(data)
            .map_err(|_| ParseError::InvalidValue)
            .and_then(crate::input::parse_artisan_command)
    };

    match parse_result {
        Ok(cmd) => {
            let traced = TracedCommand::new(cmd, CommChannel::Uart);
            let mut should_process = true;
            let mut sent = false;
            let mut channel_full = false;

            critical_section::with(|cs| {
                let multiplexer = ServiceContainer::get_multiplexer();
                let mut guard = multiplexer.borrow(cs).borrow_mut();
                if let Some(mux) = guard.as_mut() {
                    should_process = mux.should_process_command(CommChannel::Uart);
                }

                if should_process {
                    let artisan_channel = ServiceContainer::get_artisan_channel();
                    match artisan_channel.try_send(traced) {
                        Ok(()) => {
                            trace_command_enqueue(&traced, artisan_channel.len(), false);
                            sent = true;
                        }
                        Err(_) => {
                            debug!("UART artisan channel full, command dropped");
                            channel_full = true;
                        }
                    }
                }
            });

            // BUG-2c-1/BUG-2c-2 (audits 2026-10-04, 2026-10-16): a dropped
            // PROFILE/FANPROFILE/RORPROFILE must drop exactly its own staged
            // payload (newest of the matching FIFO), nothing else.
            if channel_full {
                crate::input::parser::discard_newest_staged_profile(&cmd);
            }

            if sent {
                record_queue_depth(ServiceContainer::get_artisan_channel().len());
            }
        }
        Err(error) => {
            send_parse_error_internal(error);
        }
    }
}

/// Send parse error (legacy compatibility).
///
/// Must NOT activate a channel from `None` — activation is reserved for
/// successfully parsed commands.
fn send_parse_error_internal(error: ParseError) {
    let mut should_write = true;

    critical_section::with(|cs| {
        let multiplexer = ServiceContainer::get_multiplexer();
        let mut guard = multiplexer.borrow(cs).borrow_mut();
        if let Some(mux) = guard.as_mut() {
            should_write = mux.should_write_to(CommChannel::Uart);
        }

        if should_write {
            let output_channel = ServiceContainer::get_output_channel();
            let mut message = String::<TRACE_EVENT_MAX_LEN>::new();
            let _ = message.push_str("ERR ");
            let _ = message.push_str(error.code());
            let _ = message.push_str(" ");
            let _ = message.push_str(error.message());
            crate::hardware::error_counters::try_send_output(output_channel, message);
        }
    });
}
