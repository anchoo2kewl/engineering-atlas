use anyhow::Result;
use std::process::Command;

#[test]
fn uncommitted_process_exit_does_not_publish_partial_state() -> Result<()> {
    let binary = env!("CARGO_BIN_EXE_atlas-turso-experiment");
    let dir = tempfile::tempdir()?;
    for backend in ["redb", "turso"] {
        let path = dir.path().join(format!("{backend}.db"));
        let status = Command::new(binary)
            .args(["crash", backend])
            .arg(&path)
            .status()?;
        assert_eq!(status.code(), Some(17));
        let output = Command::new(binary)
            .args(["recover", backend])
            .arg(&path)
            .output()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let report: serde_json::Value = serde_json::from_slice(&output.stdout)?;
        assert_eq!(report["uncommitted_write_absent"], true);
        assert_eq!(report["committed_capture_preserved"], true);
    }
    Ok(())
}
