use std::fs;

use intersect_memory::{
    ApiKeySource, ProviderConfig, WireProtocol, api_key, provider_availability, store_api_key,
    use_credentials_file,
};
use tempfile::TempDir;

/// One test: the credentials file is process-wide.
#[test]
fn a_stored_key_is_private_wins_over_the_environment_and_can_be_removed() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("new").join("credentials.toml");
    use_credentials_file(path.clone());
    let provider = ProviderConfig {
        protocol: WireProtocol::OpenAiCompatible,
        base_url: String::new(),
        api_key_env: "PATH".into(),
        harness: None,
        binary: None,
    };

    assert_eq!(api_key("INTERSECT_TEST_UNSET"), None);
    assert_eq!(api_key(""), None);
    assert_eq!(api_key("PATH").unwrap().source, ApiKeySource::Environment);

    store_api_key("PATH", "sk-secret").unwrap();
    store_api_key("INTERSECT_TEST_UNSET", "sk-other").unwrap();
    let key = api_key("PATH").unwrap();
    assert_eq!(key.value, "sk-secret");
    assert_eq!(key.source, ApiKeySource::Stored);
    assert!(!format!("{key:?}").contains("sk-secret"));
    assert!(provider_availability(&provider).is_ok());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    store_api_key("PATH", "").unwrap();
    assert_eq!(api_key("PATH").unwrap().source, ApiKeySource::Environment);
    assert_eq!(api_key("INTERSECT_TEST_UNSET").unwrap().value, "sk-other");
    assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);

    // A damaged file is never overwritten, and the error does not quote it.
    fs::write(&path, "sk-broken").unwrap();
    let error = store_api_key("PATH", "x").unwrap_err().to_string();
    assert!(!error.contains("sk-broken"), "{error}");
    assert_eq!(fs::read_to_string(&path).unwrap(), "sk-broken");
}
