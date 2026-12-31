//! Which stream reports fail a run, and what is said about them.

use asperitas_live::errors::{Direction, StreamErrors};
use cpal::ErrorKind;

#[test]
fn xrun_and_device_change_are_counted_without_failing() {
    let errors = StreamErrors::default();
    errors.record(Direction::Output, ErrorKind::Xrun);
    errors.record(Direction::Input, ErrorKind::Xrun);
    errors.record(Direction::Output, ErrorKind::DeviceChanged);

    assert_eq!(errors.xruns(), 2);
    assert_eq!(errors.device_changes(), 1);
    assert_eq!(errors.stream_errors(), 0);
    assert!(!errors.failed());
    assert_eq!(errors.message(), None);
}

#[test]
fn other_kinds_fail_and_name_direction_and_kind() {
    for (direction, word, kind) in [
        (Direction::Input, "input", ErrorKind::DeviceNotAvailable),
        (Direction::Output, "output", ErrorKind::StreamInvalidated),
        (Direction::Input, "input", ErrorKind::Other),
        (Direction::Output, "output", ErrorKind::BackendError),
    ] {
        let errors = StreamErrors::default();
        errors.record(direction, kind);

        assert!(errors.failed());
        assert_eq!(errors.stream_errors(), 1);
        assert_eq!(
            errors.message(),
            Some(format!("{word} stream error: {kind}"))
        );
    }
}

#[test]
fn a_later_xrun_keeps_the_fatal_message() {
    let errors = StreamErrors::default();
    errors.record(Direction::Input, ErrorKind::DeviceNotAvailable);
    let fatal = errors.message();
    errors.record(Direction::Output, ErrorKind::Xrun);
    errors.record(Direction::Output, ErrorKind::DeviceChanged);

    assert!(errors.failed());
    assert_eq!(errors.message(), fatal);
}

#[test]
fn oversize_buffer_fails_with_both_sizes() {
    let errors = StreamErrors::default();
    errors.oversize_buffer(9000, 4096);

    assert!(errors.failed());
    let message = errors.message().unwrap();
    assert!(message.contains("9000 frames"), "{message}");
    assert!(message.contains("capacity 4096"), "{message}");
}
