use super::*;

#[test]
fn debug_output_is_redacted() {
    let secret = SecretString::from("sk-secret");

    assert_eq!(&*secret, "sk-secret");
    assert_eq!(format!("{secret:?}"), "[REDACTED]");
}
