use std::fmt;
use std::ops::Deref;

use zeroize::Zeroizing;

/// A secret string, such as a provider API key.
///
/// Its memory is zeroed on drop and its `Debug` output is redacted. It
/// dereferences to `str`.
#[derive(Clone, Default)]
pub struct SecretString(Zeroizing<String>);

impl Deref for SecretString {
    type Target = str;

    fn deref(&self) -> &str {
        &self.0
    }
}

impl From<String> for SecretString {
    fn from(secret: String) -> Self {
        Self(Zeroizing::new(secret))
    }
}

impl From<&str> for SecretString {
    fn from(secret: &str) -> Self {
        secret.to_owned().into()
    }
}

impl fmt::Debug for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

#[cfg(test)]
#[path = "secret_tests.rs"]
mod tests;
