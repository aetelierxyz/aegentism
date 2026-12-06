use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use aegent_mm_runner::config::{ConfigError, Settings, is_variable_name};
use aegent_mm_runner::venue::{VenueError, key_material, read_key_file};

const EXAMPLE: &str = include_str!("../settings.example.toml");
const PLACED: &str = "example0example1example2example3example4example5example6example7";

fn scratch(name: &str) -> PathBuf {
    let directory = std::env::temp_dir().join(format!("aegent-mm-keys-{}", std::process::id()));
    std::fs::create_dir_all(&directory).expect("directory");
    directory.join(name)
}

fn key_file(name: &str, body: &str, mode: u32) -> PathBuf {
    let path = scratch(name);
    std::fs::write(&path, body).expect("written");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).expect("mode");
    path
}

fn with_files(key: &Path, secret: &Path) -> String {
    EXAMPLE
        .replace(
            "api_key_env = \"AEGENT_MM_API_KEY\"",
            &format!("api_key_file = \"{}\"", key.display()),
        )
        .replace(
            "hmac_secret_env = \"AEGENT_MM_API_SECRET\"",
            &format!("hmac_secret_file = \"{}\"", secret.display()),
        )
}

#[test]
fn a_variable_name_is_capital_letters_digits_and_underscores() {
    assert!(is_variable_name("AEGENT_MM_API_KEY"));
    assert!(is_variable_name("_KEY2"));
    assert!(!is_variable_name(""));
    assert!(!is_variable_name("2KEY"));
    assert!(!is_variable_name("aegent_key"));
    assert!(!is_variable_name(PLACED));
    assert!(!is_variable_name(&"A".repeat(49)));
}

#[test]
fn a_key_written_into_a_variable_field_is_refused_without_being_repeated() {
    for field in ["api_key_env", "hmac_secret_env"] {
        let name = if field == "api_key_env" {
            "AEGENT_MM_API_KEY"
        } else {
            "AEGENT_MM_API_SECRET"
        };
        let text = EXAMPLE.replace(
            &format!("{field} = \"{name}\""),
            &format!("{field} = \"{PLACED}\""),
        );
        let error = Settings::parse(&text).expect_err("refused");
        assert_eq!(error, ConfigError::KeyFieldNotAName);
        assert!(!error.to_string().contains(PLACED));
    }
}

#[test]
fn a_malformed_line_is_named_by_its_number_and_not_repeated() {
    let text = EXAMPLE.replace(
        "api_key_env = \"AEGENT_MM_API_KEY\"",
        &format!("api_key_env = {PLACED}"),
    );
    let error = Settings::parse(&text).expect_err("refused");
    let shown = error.to_string();
    assert!(matches!(error, ConfigError::Malformed(_)));
    assert!(shown.contains("line 4"));
    assert!(!shown.contains(PLACED));
}

#[test]
fn each_key_has_one_source() {
    let both = EXAMPLE.replace(
        "api_key_env = \"AEGENT_MM_API_KEY\"",
        "api_key_env = \"AEGENT_MM_API_KEY\"\napi_key_file = \"~/key.txt\"",
    );
    assert_eq!(Settings::parse(&both), Err(ConfigError::OneKeySourceOnly));
    let neither = EXAMPLE.replace("api_key_env = \"AEGENT_MM_API_KEY\"\n", "");
    assert_eq!(
        Settings::parse(&neither),
        Err(ConfigError::KeySourceMissing)
    );
}

#[test]
fn keys_are_read_from_files_only_their_owner_can_open() {
    let key = key_file("key-owner.txt", "the-key\n", 0o600);
    let secret = key_file("secret-owner.txt", "  the-secret\n", 0o600);
    assert_eq!(read_key_file(&key), Ok("the-key".to_string()));
    assert_eq!(read_key_file(&secret), Ok("the-secret".to_string()));
    let settings = Settings::parse(&with_files(&key, &secret)).expect("settings");
    assert!(key_material(&settings.venue).is_ok());
}

#[test]
fn a_key_file_open_to_other_users_is_refused_without_its_content() {
    let key = key_file("key-open.txt", PLACED, 0o644);
    let secret = key_file("secret-open.txt", "the-secret", 0o600);
    let Err(VenueError::Keys(why)) = read_key_file(&key) else {
        panic!("an open key file was accepted");
    };
    assert!(why.contains("chmod 600"));
    assert!(!why.contains(PLACED));
    let settings = Settings::parse(&with_files(&key, &secret)).expect("settings");
    assert!(key_material(&settings.venue).is_err());
}

#[test]
fn a_missing_or_empty_key_file_is_refused() {
    let missing = scratch("absent.txt");
    assert!(matches!(read_key_file(&missing), Err(VenueError::Keys(_))));
    let empty = key_file("empty.txt", "\n", 0o600);
    assert!(matches!(read_key_file(&empty), Err(VenueError::Keys(_))));
}

#[test]
fn a_variable_that_is_not_set_is_named_in_the_refusal() {
    let text = EXAMPLE
        .replace("AEGENT_MM_API_KEY", "AEGENT_MM_TEST_KEY_NEVER_SET")
        .replace("AEGENT_MM_API_SECRET", "AEGENT_MM_TEST_SECRET_NEVER_SET");
    let settings = Settings::parse(&text).expect("settings");
    let Err(VenueError::Keys(why)) = key_material(&settings.venue) else {
        panic!("key material was built without its variables");
    };
    assert!(why.contains("AEGENT_MM_TEST_KEY_NEVER_SET"));
}
