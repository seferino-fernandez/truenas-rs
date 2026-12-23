pub(super) const CA_PATH: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../truenas-frontend/tests/certs/ISRG_Root_X1.pem"
);
use truenas_core::{ApiVersion, Trust};
use truenas_frontend::Config;

pub(super) fn assert_flags(config: &Config, username: &str) {
    assert_eq!(config.username, username);
    assert_eq!(config.api_version, ApiVersion::current());
    let Trust::CaPem(loaded) = &config.trust else {
        panic!("expected the CA file selected by the flag")
    };
    assert_eq!(loaded, &std::fs::read(CA_PATH).unwrap());
    assert_eq!(config.connect_secs.as_secs(), 20);
    assert_eq!(config.call_secs.as_secs(), 90);
}
