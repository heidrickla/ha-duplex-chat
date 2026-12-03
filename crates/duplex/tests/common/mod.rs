//! Helpers the integration tests share.

use std::path::Path;

/// Writes an executable script at `path` through a child `sh`, so the test process never
/// holds the file open for writing: a test thread that forks meanwhile inherits no write
/// descriptor, and exec of the script cannot fail with ETXTBSY. Windows runs a `.cmd`
/// through cmd.exe, which has no such race.
pub fn write_executable(path: &Path, body: &str) {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::process::{Command, Stdio};
        let mut child = Command::new("/bin/sh")
            .args(["-c", "cat > \"$1\" && chmod 755 \"$1\"", "sh"])
            .arg(path)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(body.as_bytes())
            .unwrap();
        assert!(
            child.wait().unwrap().success(),
            "writing {}",
            path.display()
        );
    }
    #[cfg(windows)]
    std::fs::write(path, body).unwrap();
}
