//! Shared gRPC protocol contract, typed domain enums, configuration loader,
//! PII/secret sanitizer, feature flags client, and OpenTelemetry bootstrap
//! shared between the `agentic-assistant` server and thin wrapper clients.

pub mod config;
pub mod enums;
pub mod flags;
pub mod sanitize;
pub mod secrets;
pub mod telemetry;

/// Generated protobuf messages and `AssistantService` gRPC traits (`assistant.v1`).
pub mod proto {
    tonic::include_proto!("assistant.v1");
}

/// The sole supported runtime `api_version` for the `assistant.v1` contract.
pub const SUPPORTED_API_VERSION: &str = "v1";

/// Validates the request-level `api_version` routing header on every gRPC call.
/// Returns `tonic::Status::unimplemented` when missing or unsupported so callers
/// fail loudly instead of silently falling through to a mismatched handler.
pub fn validate_api_version(api_version: &str) -> Result<(), tonic::Status> {
    if api_version == SUPPORTED_API_VERSION {
        return Ok(());
    }
    let display = if api_version.trim().is_empty() {
        "<missing>"
    } else {
        api_version
    };
    Err(tonic::Status::unimplemented(format!(
        "api_version {display} not supported"
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    #[rstest]
    #[case("v1", true)]
    #[case("", false)]
    #[case("   ", false)]
    #[case("v0", false)]
    #[case("v2", false)]
    #[case("V1", false)]
    fn validate_api_version_accepts_only_v1(#[case] version: &str, #[case] expected_ok: bool) {
        let result = validate_api_version(version);
        assert_eq!(result.is_ok(), expected_ok, "version={version:?}");
        if let Err(status) = result {
            assert_eq!(status.code(), tonic::Code::Unimplemented);
            assert!(status.message().contains("not supported"));
        }
    }
}
