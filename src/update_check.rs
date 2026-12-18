//! One-shot discovery of stable Furami releases on GitHub.

use std::{
    io::{self, Read},
    sync::Arc,
    time::Duration,
};

use semver::Version;
use serde::Deserialize;
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

const LATEST_URL: &str = "https://api.github.com/repos/Anthodev/furami/releases/latest";
const RELEASE_PAGE: &str = "https://github.com/Anthodev/furami/releases/tag/";
const MAX_BODY_BYTES: usize = 1024 * 1024;

#[derive(Deserialize)]
struct GitHubRelease {
    tag_name: String,
    draft: bool,
    prerelease: bool,
}

/// Successful outcome of a stable-release check.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UpdateStatus {
    /// GitHub's latest stable release is strictly newer than this build.
    Latest(Release),
    /// GitHub's latest stable release is equal to or older than this build.
    UpToDate,
}

/// A validated Furami release and its page on GitHub.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Release {
    version: String,
    url: String,
}

impl Release {
    /// The release version without the leading `v`.
    pub fn version(&self) -> &str {
        &self.version
    }

    /// The fixed Furami repository's release page, not an API-supplied link.
    pub fn url(&self) -> &str {
        &self.url
    }
}

/// Why the check could not determine the update status.
#[derive(Debug, thiserror::Error)]
pub enum UpdateCheckError {
    #[error("invalid Furami build version")]
    InvalidCurrentVersion(#[source] semver::Error),
    #[error("GitHub release request failed")]
    Request(#[source] Box<ureq::Error>),
    #[error("GitHub release request returned HTTP {0}")]
    HttpStatus(u16),
    #[error("could not read GitHub release response")]
    ReadResponse(#[source] io::Error),
    #[error("GitHub release response exceeds {MAX_BODY_BYTES} bytes")]
    ResponseTooLarge,
    #[error("invalid GitHub release response")]
    InvalidResponse(#[source] serde_json::Error),
    #[error("release tag is not a v-prefixed semantic version")]
    InvalidTag,
    #[error("GitHub response does not describe a stable release")]
    UnstableRelease,
}

/// Check GitHub once against the running Furami build's version.
///
/// This performs blocking network I/O; call it on a background executor,
/// never on the UI thread. It neither opens the release page nor downloads it.
pub fn check() -> Result<UpdateStatus, UpdateCheckError> {
    let current = Version::parse(env!("CARGO_PKG_VERSION"))
        .map_err(UpdateCheckError::InvalidCurrentVersion)?;
    let mut response = github_agent()
        .get(LATEST_URL)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .call()
        .map_err(|error| UpdateCheckError::Request(Box::new(error)))?;

    evaluate_response(
        response.status().as_u16(),
        response.body_mut().as_reader(),
        &current,
    )
}

fn github_agent() -> ureq::Agent {
    #[expect(
        deprecated,
        reason = "use classical TLS to avoid the AWS-LC build in the AppImage"
    )]
    let crypto = Arc::new(rustls::crypto::ring::default_provider());

    ureq::Agent::config_builder()
        .tls_config(
            TlsConfig::builder()
                .provider(TlsProvider::Rustls)
                .root_certs(RootCerts::WebPki)
                .unversioned_rustls_crypto_provider(crypto)
                .build(),
        )
        .https_only(true)
        .proxy(None)
        .max_redirects(0)
        .http_status_as_error(false)
        .user_agent(concat!("furami/", env!("CARGO_PKG_VERSION")))
        .max_response_header_size(32 * 1024)
        .timeout_global(Some(Duration::from_secs(10)))
        .timeout_resolve(Some(Duration::from_secs(3)))
        .timeout_connect(Some(Duration::from_secs(5)))
        .build()
        .new_agent()
}

fn evaluate_response(
    status: u16,
    body: impl Read,
    current: &Version,
) -> Result<UpdateStatus, UpdateCheckError> {
    if status != 200 {
        return Err(UpdateCheckError::HttpStatus(status));
    }

    let mut bytes = Vec::new();
    body.take(MAX_BODY_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(UpdateCheckError::ReadResponse)?;
    if bytes.len() > MAX_BODY_BYTES {
        return Err(UpdateCheckError::ResponseTooLarge);
    }

    let release: GitHubRelease =
        serde_json::from_slice(&bytes).map_err(UpdateCheckError::InvalidResponse)?;
    if release.draft || release.prerelease {
        return Err(UpdateCheckError::UnstableRelease);
    }

    let version = release
        .tag_name
        .strip_prefix('v')
        .and_then(|version| Version::parse(version).ok())
        .ok_or(UpdateCheckError::InvalidTag)?;
    if !version.pre.is_empty() {
        return Err(UpdateCheckError::UnstableRelease);
    }
    if !version.cmp_precedence(current).is_gt() {
        return Ok(UpdateStatus::UpToDate);
    }

    // Strict SemVer validation excludes path delimiters and escape sequences.
    // In particular, never accept an html_url from the response.
    Ok(UpdateStatus::Latest(Release {
        version: version.to_string(),
        url: format!("{RELEASE_PAGE}{}", release.tag_name),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn payload(tag: &str, draft: bool, prerelease: bool) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "tag_name": tag,
            "draft": draft,
            "prerelease": prerelease,
            "html_url": "https://example.invalid/not-a-trusted-release-page"
        }))
        .unwrap()
    }

    fn evaluate(tag: &str, current: &str) -> Result<UpdateStatus, UpdateCheckError> {
        evaluate_response(
            200,
            payload(tag, false, false).as_slice(),
            &Version::parse(current).unwrap(),
        )
    }

    #[test]
    fn transport_is_https_only_bounded_and_does_not_follow_redirects() {
        let agent = github_agent();
        let config = agent.config();
        assert!(config.https_only());
        assert_eq!(config.tls_config().provider(), TlsProvider::Rustls);
        assert!(matches!(
            config.tls_config().root_certs(),
            RootCerts::WebPki
        ));
        assert!(!config.tls_config().disable_verification());
        assert_eq!(config.max_redirects(), 0);
        assert!(config.proxy().is_none());
        assert!(!config.http_status_as_error());
        assert_eq!(config.max_response_header_size(), 32 * 1024);
        assert_eq!(config.timeouts().global, Some(Duration::from_secs(10)));
        assert_eq!(config.timeouts().resolve, Some(Duration::from_secs(3)));
        assert_eq!(config.timeouts().connect, Some(Duration::from_secs(5)));
    }

    #[test]
    fn only_a_strictly_newer_release_is_an_update() {
        for tag in ["v2.9.0", "v2.8.9", "v2.9.0+build.2"] {
            assert_eq!(
                evaluate(tag, "2.9.0+build.1").unwrap(),
                UpdateStatus::UpToDate
            );
        }
        let UpdateStatus::Latest(release) = evaluate("v2.10.0+build.1", "2.9.0").unwrap() else {
            panic!("expected 2.10.0 to be newer than 2.9.0");
        };
        assert_eq!(release.version(), "2.10.0+build.1");
        assert_eq!(
            release.url(),
            "https://github.com/Anthodev/furami/releases/tag/v2.10.0+build.1"
        );
    }

    #[test]
    fn malformed_or_unsafe_tags_are_rejected() {
        for tag in [
            "2.10.0",
            "V2.10.0",
            "v2.10",
            "v02.10.0",
            "v2.10.0 ",
            "v2.10.0/../../other",
            "v2.10.0+%2fother",
            "v2.10.0#other",
        ] {
            assert!(
                matches!(evaluate(tag, "2.9.0"), Err(UpdateCheckError::InvalidTag)),
                "{tag}"
            );
        }
    }

    #[test]
    fn drafts_prereleases_and_prerelease_tags_are_rejected() {
        let current = Version::parse("2.9.0").unwrap();
        for (tag, draft, prerelease) in [
            ("v2.10.0", true, false),
            ("v2.10.0", false, true),
            ("v2.10.0-rc.1", false, false),
        ] {
            assert!(matches!(
                evaluate_response(200, payload(tag, draft, prerelease).as_slice(), &current),
                Err(UpdateCheckError::UnstableRelease)
            ));
        }
    }

    #[test]
    fn malformed_or_incomplete_response_is_a_failure() {
        let current = Version::parse("2.9.0").unwrap();
        for body in [
            &b"not JSON"[..],
            br#"{"tag_name":"v2.10.0","draft":false}"#,
            br#"{"tag_name":42,"draft":false,"prerelease":false}"#,
        ] {
            assert!(matches!(
                evaluate_response(200, body, &current),
                Err(UpdateCheckError::InvalidResponse(_))
            ));
        }
    }

    #[test]
    fn only_http_ok_is_processed() {
        struct MustNotRead;

        impl Read for MustNotRead {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                panic!("non-200 body must not be read");
            }
        }

        let current = Version::parse("2.9.0").unwrap();
        for status in [206, 302, 403, 404, 429, 502] {
            assert!(matches!(
                evaluate_response(status, MustNotRead, &current),
                Err(UpdateCheckError::HttpStatus(code)) if code == status
            ));
        }
    }

    #[test]
    fn response_body_is_bounded_even_without_content_length() {
        let current = Version::parse("2.9.0").unwrap();
        let mut body = payload("v2.9.0", false, false);
        body.resize(MAX_BODY_BYTES, b' ');
        assert_eq!(
            evaluate_response(200, body.as_slice(), &current).unwrap(),
            UpdateStatus::UpToDate
        );

        body.extend_from_slice(b"  ");
        let mut stream = body.as_slice();
        assert!(matches!(
            evaluate_response(200, &mut stream, &current),
            Err(UpdateCheckError::ResponseTooLarge)
        ));
        assert_eq!(stream, b" ");
    }

    #[test]
    fn body_read_error_is_not_treated_as_an_invalid_or_current_release() {
        struct TimedOut;

        impl Read for TimedOut {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::from(io::ErrorKind::TimedOut))
            }
        }

        let current = Version::parse("2.9.0").unwrap();
        assert!(matches!(
            evaluate_response(200, TimedOut, &current),
            Err(UpdateCheckError::ReadResponse(error)) if error.kind() == io::ErrorKind::TimedOut
        ));
    }
}
