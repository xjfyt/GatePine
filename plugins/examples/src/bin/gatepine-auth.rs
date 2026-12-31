//! Minimal authorization plugin. Replace the decision with your identity service.
use gatepine_plugin_sdk::{Authorize, Capabilities, Credential, Decision, Plugin, ReportMode};
use sha2::{Digest, Sha256};
use std::{env, io, path::Path};
use subtle::ConstantTimeEq;

struct BusinessLogin([u8; 32]);

impl BusinessLogin {
    fn new(token: &str) -> io::Result<Self> {
        if !(16..=2048).contains(&token.len()) || !token.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid GATEPINE_DEMO_BEARER",
            ));
        }
        Ok(Self(Sha256::digest(token.as_bytes()).into()))
    }
}

impl Plugin for BusinessLogin {
    const CAPABILITIES: Option<Capabilities> = Some(Capabilities {
        credential: Credential::Bearer,
        requires_consumer: false,
        report: ReportMode::Disabled,
    });

    async fn authorize(&self, request: &Authorize) -> io::Result<Decision> {
        if request.report {
            return Err(io::ErrorKind::Unsupported.into());
        }
        let Some(token) = &request.bearer else {
            return Ok(Decision::Unauthorized);
        };
        let digest = Sha256::digest(token.as_bytes());
        Ok(if bool::from(self.0.ct_eq(&digest[..])) {
            Decision::Allow
        } else {
            Decision::Unauthorized
        })
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> io::Result<()> {
    let mut args = env::args_os().skip(1);
    let (Some(socket), None) = (args.next(), args.next()) else {
        return Err(io::Error::other(
            "usage: gatepine-auth <absolute-socket-path>",
        ));
    };
    let plugin = BusinessLogin::new(
        &env::var("GATEPINE_DEMO_BEARER")
            .map_err(|_| io::Error::other("set GATEPINE_DEMO_BEARER"))?,
    )?;
    gatepine_plugin_examples::run(Path::new(&socket), plugin).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn only_accepts_expected_credential_without_report() {
        let sample = "local-example-only";
        let plugin = BusinessLogin::new(sample).unwrap();
        assert!(BusinessLogin::new("short").is_err());
        assert!(BusinessLogin::new("a space is invalid").is_err());
        let mut request = Authorize {
            version: 1,
            request_id: uuid::Uuid::new_v4(),
            revision: 1,
            policy: "check".into(),
            route: "demo".into(),
            method: "GET".into(),
            consumer_policy: None,
            consumer: None,
            bearer: None,
            report: false,
        };
        assert_eq!(
            plugin.authorize(&request).await.unwrap(),
            Decision::Unauthorized
        );
        request.bearer = Some("different-test-key".into());
        assert_eq!(
            plugin.authorize(&request).await.unwrap(),
            Decision::Unauthorized
        );
        request.bearer = Some(sample.into());
        assert_eq!(plugin.authorize(&request).await.unwrap(), Decision::Allow);
        request.report = true;
        assert!(plugin.authorize(&request).await.is_err());
    }
}
