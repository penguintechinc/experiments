//! Linux AF_VSOCK transport support with explicit fail-loud behavior when unavailable.

use crate::error::DaemonError;

/// Validates and initializes an AF_VSOCK listener on Linux when safe `OwnedFd` support exists.
///
/// Under the workspace `unsafe_code = "deny"` rule, `nix 0.31.4::accept4` returns a raw file
/// descriptor that cannot be converted into an `OwnedFd` without `unsafe`, so attempting to
/// bind `--vsock-port` fails loudly with an explicit diagnostic rather than silently ignoring it.
pub fn bind_vsock_incoming(port: u32) -> Result<(), DaemonError> {
    if port == 0 {
        return Err(DaemonError::InvalidInput(
            "vsock_port must be greater than zero".to_string(),
        ));
    }

    #[cfg(not(target_os = "linux"))]
    {
        Err(DaemonError::Vsock(format!(
            "AF_VSOCK transport on port {port} is only supported on Linux hosts"
        )))
    }

    #[cfg(target_os = "linux")]
    {
        use nix::sys::socket::{AddressFamily, SockFlag, SockType, socket};

        // Probe kernel vsock availability first to report precise diagnostics.
        match socket(
            AddressFamily::Vsock,
            SockType::Stream,
            SockFlag::SOCK_CLOEXEC | SockFlag::SOCK_NONBLOCK,
            None,
        ) {
            Ok(_fd) => Err(DaemonError::Vsock(format!(
                "AF_VSOCK port {port} cannot start async accept loop without unsafe RawFd conversion in nix 0.31.4 (workspace forbids unsafe; use Unix domain socket or TCP+TLS)"
            ))),
            Err(err) => Err(DaemonError::Vsock(format!(
                "AF_VSOCK kernel socket unavailable on port {port}: {err}"
            ))),
        }
    }
}
