use mergetx_verify::{
    process::{Limits, run},
    verify,
};
use std::{
    fs,
    time::{SystemTime, UNIX_EPOCH},
};

#[test]
fn public_api_checks_renamed_reverse_workspace_dependency() {
    let temp = std::env::temp_dir().canonicalize().unwrap();
    let root = temp.join(format!(
        "mergetx-deps-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(root.join("api/src")).unwrap();
    fs::create_dir_all(root.join("consumer/src")).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"api\", \"consumer\"]\nresolver = \"3\"\n",
    )
    .unwrap();
    fs::write(
        root.join("api/Cargo.toml"),
        "[package]\nname = \"api\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    fs::write(root.join("consumer/Cargo.toml"), "[package]\nname = \"consumer\"\nversion = \"0.0.0\"\nedition = \"2024\"\n[dependencies]\nrenamed = { package = \"api\", path = \"../api\" }\n").unwrap();
    fs::write(
        root.join("api/src/lib.rs"),
        "pub fn value() -> String { String::new() }",
    )
    .unwrap();
    fs::write(
        root.join("consumer/src/lib.rs"),
        "pub fn caller() -> u8 { renamed::value() }",
    )
    .unwrap();
    assert!(
        run(
            "cargo",
            &["generate-lockfile", "--offline"],
            &root,
            &[],
            None,
            &Limits::default()
        )
        .unwrap()
        .success
    );
    let result = verify(
        &root,
        &["api/src/lib.rs".into()],
        true,
        false,
        &root.join("target"),
        &Limits::default(),
    )
    .unwrap();
    assert!(!result.passed);
    assert_eq!(result.packages, vec!["api", "consumer"]);
    assert!(
        result
            .diagnostics
            .iter()
            .any(|d| d.code.as_deref() == Some("E0308")
                && d.file.as_deref() == Some("consumer/src/lib.rs")),
        "{result:?}"
    );
    let resolved = root.canonicalize().unwrap();
    assert_eq!(resolved.parent(), Some(temp.as_path()));
    fs::remove_dir_all(resolved).unwrap();
}
