//! Why a VM process panicked before its guest answered. The SDK reads the boot error record of a
//! process that exited, and without one reports the exit status alone.

use std::panic;
use std::path::PathBuf;

use microsandbox_runtime::RuntimeError;
use microsandbox_runtime::boot_error::BootError;

/// Makes the first panic of this process leave a boot error record in `log_dir`. Drops the record
/// of an earlier boot, which a panic after the guest answered can leave behind.
pub fn record_panics(log_dir: PathBuf) {
    let _ = BootError::delete(&log_dir);
    let print = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        print(info);
        if BootError::path_in(&log_dir).exists() {
            return;
        }
        let reason = info.payload_as_str().unwrap_or("no reason given");
        let place = info
            .location()
            .map(|location| format!(" ({}:{})", location.file(), location.line()))
            .unwrap_or_default();
        let error = RuntimeError::Custom(format!("the VM process crashed: {reason}{place}"));
        if let Err(error) = BootError::from_runtime_error(&error).write_atomic(&log_dir) {
            eprintln!("failed to record the panic: {error}");
        }
    }));
}

#[cfg(test)]
mod tests {
    use std::thread;

    use tempfile::TempDir;

    use super::*;

    const STALE: &str = "an earlier boot";
    const CAUSE: &str = "Error creating the Kvm object: Error(13)";
    const CONSEQUENCE: &str = "a poisoned lock";

    #[test]
    fn the_first_panic_replaces_the_record_of_an_earlier_boot() {
        let logs = TempDir::new().unwrap();
        BootError::from_runtime_error(&RuntimeError::Custom(STALE.into()))
            .write_atomic(logs.path())
            .unwrap();
        let original = panic::take_hook();
        record_panics(logs.path().to_path_buf());
        assert!(BootError::read(logs.path()).unwrap().is_none());

        for reason in [CAUSE, CONSEQUENCE] {
            thread::spawn(move || panic!("{reason}"))
                .join()
                .unwrap_err();
        }
        panic::set_hook(original);

        let message = BootError::read(logs.path()).unwrap().unwrap().message;
        assert!(message.contains(CAUSE), "{message}");
        assert!(message.contains(file!()), "{message}");
    }
}
