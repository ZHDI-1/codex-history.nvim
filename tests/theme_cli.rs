use std::process::Command;

#[test]
fn machine_json_ignores_auto_detection_and_unrelated_theme_file() {
    let output = Command::new(env!("CARGO_BIN_EXE_codex-history"))
        .args([
            "--theme",
            "auto",
            "--theme-file",
            "/definitely/not/a/theme.json",
            "backends",
        ])
        .env("TERM", "xterm-256color")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(
        !stdout.contains('\u{1b}'),
        "machine output contained terminal controls"
    );
    let value: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
    assert_eq!(value["protocol_version"], 1);
    assert!(value["backends"].is_array());
    assert!(output.stderr.is_empty());
}
