//! Makes worterbuch read-only for everyone but nmouse itself.
//!
//! By default everyone who can reach worterbuch can write to it. With a secret set, access via
//! network requires a token signed with it, and nmouse only hands out tokens for reading. Debug
//! builds leave it open, see [`Config::access_control`](crate::config::Config::access_control).

use crate::keys;
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode, get_current_timestamp};
use serde_json::json;
use std::time::Duration;
use uuid::Uuid;

/// Tokens are only checked when connecting, for which a new one is requested each time.
const VALIDITY: Duration = Duration::from_secs(300);

#[derive(Clone)]
pub struct Tokens {
    secret: String,
}

impl Default for Tokens {
    fn default() -> Self {
        // from the operating system's random number generator
        Self {
            secret: format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple()),
        }
    }
}

impl Tokens {
    pub fn secret(&self) -> &str {
        &self.secret
    }

    pub fn read_only(&self) -> Result<String, jsonwebtoken::errors::Error> {
        let claims = json!({
            "sub": "nmouse-web-ui",
            "name": "nmouse web UI",
            "exp": get_current_timestamp() + VALIDITY.as_secs(),
            "worterbuchPrivileges": { "read": [keys::ALL] }
        });
        encode(
            &Header::new(Algorithm::HS256),
            &claims,
            &EncodingKey::from_secret(self.secret.as_bytes())?,
        )
    }
}
