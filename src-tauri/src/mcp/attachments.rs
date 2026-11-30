//! Fork: hand an attachment to an agent as a file (e.g. for Paperless).
//!
//! The file is copied out of Skim's cache into an export folder and scanned
//! with Microsoft Defender (`MpCmdRun.exe -Scan -ScanType 3`) before its path
//! is returned. A file Defender flags is deleted again and reported, never
//! handed out. If Defender cannot run, the export fails rather than passing on
//! an unscanned file.

use serde_json::{json, Value};
use std::path::{Path, PathBuf};

pub struct Exported {
    pub path: PathBuf,
    pub sha256: String,
    pub size: u64,
}

/// Where exports land when the caller gives no folder.
pub fn default_dir(app_data: &Path, message_id: i64) -> PathBuf {
    app_data.join("mcp-export").join(message_id.to_string())
}

/// Keep a mail-supplied filename from escaping the folder or tripping Windows.
pub fn safe_name(name: Option<&str>, attachment_id: i64) -> String {
    let raw = name.unwrap_or("").trim();
    let mut s: String = raw
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    s = s.trim_matches(|c| c == '.' || c == ' ').to_string();
    if s.is_empty() {
        s = format!("attachment-{attachment_id}");
    }
    let stem_upper = s.split('.').next().unwrap_or("").to_ascii_uppercase();
    let reserved = ["CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "LPT1", "LPT2", "LPT3"];
    if reserved.contains(&stem_upper.as_str()) {
        s = format!("_{s}");
    }
    s.chars().take(180).collect()
}

pub async fn copy_and_hash(src: &Path, dir: &Path, name: &str) -> std::io::Result<Exported> {
    use sha2::{Digest, Sha256};
    tokio::fs::create_dir_all(dir).await?;
    let dest = dir.join(name);
    let bytes = tokio::fs::read(src).await?;
    tokio::fs::write(&dest, &bytes).await?;
    let digest = Sha256::digest(&bytes);
    let sha256 = digest.iter().map(|b| format!("{b:02x}")).collect();
    Ok(Exported { path: dest, sha256, size: bytes.len() as u64 })
}

fn defender() -> Option<PathBuf> {
    let pf = std::env::var_os("ProgramFiles").map(PathBuf::from)?;
    let p = pf.join("Windows Defender").join("MpCmdRun.exe");
    p.exists().then_some(p)
}

/// `Ok(None)` = clean, `Ok(Some(report))` = threat found, `Err` = could not scan.
pub async fn scan(path: &Path) -> Result<Option<String>, String> {
    let exe = defender().ok_or("Microsoft Defender (MpCmdRun.exe) not found")?;
    let target = path.to_path_buf();
    let out = tokio::task::spawn_blocking(move || {
        let mut cmd = std::process::Command::new(exe);
        cmd.args(["-Scan", "-ScanType", "3", "-DisableRemediation", "-File"])
            .arg(&target);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        cmd.output()
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| format!("Defender did not start: {e}"))?;
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    match out.status.code() {
        Some(0) => Ok(None),
        Some(2) => Ok(Some(text.trim().chars().take(2000).collect())),
        code => Err(format!("Defender scan failed (exit {code:?}): {}", text.trim())),
    }
}

pub fn result_json(e: &Exported, filename: &str, mime: Option<&str>) -> Value {
    json!({
        "path": e.path.to_string_lossy(),
        "filename": filename,
        "mimeType": mime,
        "size": e.size,
        "sha256": e.sha256,
        "scan": "clean (Microsoft Defender)",
    })
}

#[cfg(test)]
mod tests {
    use super::safe_name;

    #[test]
    fn names_cannot_escape_or_be_reserved() {
        assert_eq!(safe_name(Some("..\\..\\evil.exe"), 1), "_.._evil.exe");
        assert_eq!(safe_name(Some("a/b:c?.pdf"), 1), "a_b_c_.pdf");
        assert_eq!(safe_name(Some("  "), 7), "attachment-7");
        assert_eq!(safe_name(Some("con.txt"), 1), "_con.txt");
        assert_eq!(safe_name(None, 3), "attachment-3");
    }
}
