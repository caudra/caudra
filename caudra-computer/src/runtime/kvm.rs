//! Whether this process may start VMs. The VMM panics when it cannot open KVM, so Caudra asks
//! first and says how to fix it.

use rustix::fs::{Mode, OFlags, open};
use rustix::io::Errno;
use thiserror::Error;

const DEVICE: &str = "/dev/kvm";

#[derive(Debug, Error, PartialEq, Eq)]
pub enum KvmError {
    #[error(
        "computers need KVM, and this machine has no working {DEVICE}. Turn on hardware virtualization (Intel VT-x or AMD-V) in its firmware. A virtual server needs nested virtualization from its provider, and a container needs {DEVICE} passed to it"
    )]
    Missing,
    #[error(
        "computers need KVM, and the account that runs Caudra may not open {DEVICE}. Add it to the group that owns {DEVICE}, usually with `sudo usermod -aG kvm USER`, then restart the machine"
    )]
    Denied,
    #[error("computers need KVM, and {DEVICE} does not open: {0}")]
    Unusable(Errno),
}

impl From<Errno> for KvmError {
    fn from(errno: Errno) -> Self {
        match errno {
            Errno::NOENT | Errno::NODEV | Errno::NXIO => Self::Missing,
            Errno::ACCESS | Errno::PERM => Self::Denied,
            errno => Self::Unusable(errno),
        }
    }
}

/// Opens KVM as the VMM does.
pub fn check() -> Result<(), KvmError> {
    open(DEVICE, OFlags::RDWR | OFlags::CLOEXEC, Mode::empty())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    #[test_case(Errno::NOENT, KvmError::Missing ; "no_device")]
    #[test_case(Errno::NODEV, KvmError::Missing ; "a_device_without_its_module")]
    #[test_case(Errno::ACCESS, KvmError::Denied ; "a_device_of_another_group")]
    #[test_case(Errno::PERM, KvmError::Denied ; "a_device_a_container_withholds")]
    #[test_case(Errno::MFILE, KvmError::Unusable(Errno::MFILE) ; "another_failure")]
    fn a_failed_open_names_its_cause(errno: Errno, expected: KvmError) {
        assert_eq!(KvmError::from(errno), expected);
    }
}
